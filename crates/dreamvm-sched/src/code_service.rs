//! Scheduler-owned execution for explicit `code:*` operations.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use dreamvm_code_server::{
    ActivatedExecutionModule, CodePath, CodeServer, LoadedFilename, ModuleActivationRetry,
    StageModuleError, StagedModuleToken,
};
#[cfg(target_pointer_width = "64")]
use dreamvm_code_server::{
    ModuleActivationBatchPreparationFailure, ModuleActivationBatchReservationFailure,
    ModuleActivationFailure,
};

use dreamvm_error::{Class, TrapCompletion};

#[cfg(feature = "test-observability")]
use dreamvm_interp::code_service_observation::{
    CodeServiceObservation, CodeServiceObservationTicket, CodeServiceTerminal,
};
use dreamvm_interp::{
    AtomicLoadInput, CodeService, CodeServiceBinary, CodeServiceOperation, ModuleStatusRequest,
    RELEASE_INSTALL_CHECK_MARKER, RELEASE_INSTALL_CONTINUE, RELEASE_INSTALL_MISMATCH,
};
use dreamvm_ir::DreamModule;
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_process::TrapFuture;

use dreamvm_term::OwnedTerm;

use dreamvm_term::{AtomIndex, Pid as DreamPid};

use erly_symbols::Atom;

use crate::{DirectSpawnError, EntryPoint, Scheduler, SchedulerId};

macro_rules! code_server_lock {
    ($server:expr, $observation:expr, $kind:expr) => {{
        #[cfg(feature = "test-observability")]
        {
            let timer = $observation.start_timer();
            let guard = $server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            $observation.record_code_server_lock($kind, timer);
            guard
        }
        #[cfg(not(feature = "test-observability"))]
        {
            $server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }
    }};
}

pub(crate) type OperationId = u64;

pub(crate) struct CodeServiceReply {
    pub(crate) completion: TrapCompletion,
    pub(crate) reductions: u32,
}

fn code_reply(outcome: CodeServiceOutcome, reductions: u32) -> CodeServiceReply {
    if let Ok(CodeServiceValue::ErrorList(errors)) = &outcome {
        tracing::debug!(target: "dreamvm_sched::code_service", ?errors,
            "code operation module errors");
    }
    CodeServiceReply {
        completion: selected_code_completion(outcome),
        reductions,
    }
}

struct QueuedOperation {
    id: OperationId,
    caller: DreamPid,
    origin: SchedulerId,
    operation: CodeServiceOperation,
    load_binary_purge: Option<dreamvm_interp::LoadBinaryPurgeService>,
    reply: tokio::sync::oneshot::Sender<CodeServiceReply>,
    origin_notify: Arc<tokio::sync::Notify>,
    #[cfg(feature = "test-observability")]
    observation: CodeServiceObservationTicket,
}

struct ActiveClaim {
    id: OperationId,
    caller: DreamPid,
    owner: SchedulerId,
    owner_notify: Arc<tokio::sync::Notify>,
    cancelled: bool,
}

enum QueuedCodeOperation {
    New(QueuedOperation),
    ResumeOnLoad(ActiveClaim),
}

enum ClaimedCodeOperation {
    New(QueuedOperation),
    ResumeOnLoad(OperationId),
}

/// One serialized explicit-code-operation lane per VM.
pub(crate) struct CodeOperationQueue {
    pub(crate) prepared: Arc<PreparedModuleCache>,
    next_id: OperationId,
    waiting: VecDeque<QueuedCodeOperation>,
    active: Option<ActiveClaim>,
    on_load: Vec<ActiveClaim>,
    #[cfg(feature = "test-observability")]
    observation: Arc<CodeServiceObservation>,
}

impl CodeOperationQueue {
    pub(crate) fn new(
        #[cfg(feature = "test-observability")] observation: Arc<CodeServiceObservation>,
    ) -> Self {
        Self {
            prepared: Arc::new(PreparedModuleCache::default()),
            next_id: 1,
            waiting: VecDeque::new(),
            active: None,
            on_load: Vec::new(),
            #[cfg(feature = "test-observability")]
            observation,
        }
    }

    // The optional observation ticket follows this exact queue admission;
    // grouping it with the route would obscure the production ownership split.
    #[cfg_attr(feature = "test-observability", allow(clippy::too_many_arguments))]
    fn push(
        &mut self,
        caller: DreamPid,
        origin: SchedulerId,
        operation: CodeServiceOperation,
        load_binary_purge: Option<dreamvm_interp::LoadBinaryPurgeService>,
        reply: tokio::sync::oneshot::Sender<CodeServiceReply>,
        origin_notify: Arc<tokio::sync::Notify>,
        #[cfg(feature = "test-observability")] observation: CodeServiceObservationTicket,
    ) {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("code-operation identity space exhausted");
        self.waiting
            .push_back(QueuedCodeOperation::New(QueuedOperation {
                id,
                caller,
                origin,
                operation,
                load_binary_purge,
                reply,
                origin_notify,
                #[cfg(feature = "test-observability")]
                observation,
            }));
    }

    /// Pull every read-only query this scheduler submitted, regardless of
    /// whether a mutating operation currently holds the lane.
    ///
    /// The lane exists to order code-server *mutations*. A hook or mutation
    /// can legitimately query the code path before its client completes. OTP's
    /// `crypto:on_load/0` reaches `code:where_is_file/1` through
    /// `application:load/1`. Holding those queries behind the load deadlocks:
    /// the load cannot finish until the hook returns, and the hook cannot
    /// return until the query is answered. Queries take no staging token and
    /// commit no generation, so they need no ordering against the load.
    fn claim_concurrent_queries(&mut self, owner: SchedulerId) -> Vec<QueuedOperation> {
        let mut claimed = Vec::new();
        let mut index = 0;
        while index < self.waiting.len() {
            let take = matches!(&self.waiting[index], QueuedCodeOperation::New(operation)
                if operation.origin == owner && !operation.reply.is_closed()
                    && is_concurrent_query(&operation.operation));
            if take {
                let Some(QueuedCodeOperation::New(operation)) = self.waiting.remove(index) else {
                    unreachable!("the checked query remains queued under the lock")
                };
                #[cfg(feature = "test-observability")]
                self.observation
                    .record_concurrent_query_claim(operation.observation);
                claimed.push(operation);
            } else {
                index += 1;
            }
        }
        claimed
    }

    fn claim(
        &mut self,
        owner: SchedulerId,
        owner_notify: &Arc<tokio::sync::Notify>,
    ) -> Option<ClaimedCodeOperation> {
        if self.active.is_some() {
            return None;
        }
        while matches!(self.waiting.front(), Some(QueuedCodeOperation::New(operation))
            if operation.reply.is_closed())
        {
            let Some(QueuedCodeOperation::New(cancelled)) = self.waiting.pop_front() else {
                unreachable!("the checked cancelled operation remains queued")
            };
            #[cfg(feature = "test-observability")]
            self.observation.record_terminal(
                cancelled.observation,
                CodeServiceTerminal::CancelledQueued,
                None,
            );
            #[cfg(not(feature = "test-observability"))]
            drop(cancelled);
        }
        let origin = match self.waiting.front()? {
            QueuedCodeOperation::New(operation) => operation.origin,
            QueuedCodeOperation::ResumeOnLoad(claim) => claim.owner,
        };
        if origin != owner {
            return None;
        }
        match self
            .waiting
            .pop_front()
            .expect("front checked under the queue lock")
        {
            QueuedCodeOperation::New(operation) => {
                #[cfg(feature = "test-observability")]
                self.observation
                    .record_serialized_claim(operation.observation);
                self.active = Some(ActiveClaim {
                    id: operation.id,
                    caller: operation.caller.clone(),
                    owner,
                    owner_notify: Arc::clone(owner_notify),
                    cancelled: false,
                });
                Some(ClaimedCodeOperation::New(operation))
            }
            QueuedCodeOperation::ResumeOnLoad(claim) => {
                let id = claim.id;
                self.active = Some(claim);
                Some(ClaimedCodeOperation::ResumeOnLoad(id))
            }
        }
    }

    fn is_idle(&self) -> bool {
        self.active.is_none() && self.waiting.is_empty() && self.on_load.is_empty()
    }

    fn retained_claim(&self, owner: SchedulerId, id: OperationId) -> Option<&ActiveClaim> {
        self.active
            .iter()
            .chain(self.on_load.iter())
            .chain(self.waiting.iter().filter_map(|entry| match entry {
                QueuedCodeOperation::ResumeOnLoad(claim) => Some(claim),
                QueuedCodeOperation::New(_) => None,
            }))
            .find(|claim| claim.owner == owner && claim.id == id)
    }

    fn is_cancelled(&self, owner: SchedulerId, id: OperationId) -> bool {
        self.retained_claim(owner, id)
            .is_none_or(|claim| claim.cancelled)
    }

    fn notify_front(&self) {
        match self.waiting.front() {
            Some(QueuedCodeOperation::New(operation)) => operation.origin_notify.notify_one(),
            Some(QueuedCodeOperation::ResumeOnLoad(claim)) => claim.owner_notify.notify_one(),
            None => {}
        }
    }

    fn complete(&mut self, owner: SchedulerId, id: OperationId) {
        if self
            .active
            .as_ref()
            .is_some_and(|claim| claim.owner == owner && claim.id == id)
        {
            self.active = None;
            self.notify_front();
        }
    }

    /// Both the scheduler operation and this claim reserve their parking seats
    /// before either leaves the active lane, under one exclusive owner turn.
    fn park_on_load(&mut self, owner: SchedulerId, id: OperationId) {
        let claim = self
            .active
            .take()
            .expect("hook wait retains its original active claim");
        assert!(claim.owner == owner && claim.id == id);
        self.on_load.push(claim);
        self.notify_front();
    }

    fn queue_on_load_resume(&mut self, owner: SchedulerId, id: OperationId) -> bool {
        let Some(index) = self
            .on_load
            .iter()
            .position(|claim| claim.owner == owner && claim.id == id)
        else {
            assert!(
                self.retained_claim(owner, id).is_some(),
                "a queued hook resume retains its claim"
            );
            return true;
        };
        if self.waiting.try_reserve(1).is_err() {
            return false;
        }
        let claim = self.on_load.swap_remove(index);
        self.waiting
            .push_back(QueuedCodeOperation::ResumeOnLoad(claim));
        self.notify_front();
        true
    }

    pub(crate) fn cancel_caller(&mut self, caller: &DreamPid) {
        let mut index = 0;
        while index < self.waiting.len() {
            match &mut self.waiting[index] {
                QueuedCodeOperation::New(operation) if &operation.caller == caller => {
                    let Some(QueuedCodeOperation::New(cancelled)) = self.waiting.remove(index)
                    else {
                        unreachable!("checked queued caller")
                    };
                    #[cfg(feature = "test-observability")]
                    self.observation.record_terminal(
                        cancelled.observation,
                        CodeServiceTerminal::CancelledQueued,
                        None,
                    );
                    #[cfg(not(feature = "test-observability"))]
                    drop(cancelled);
                    continue;
                }
                QueuedCodeOperation::ResumeOnLoad(claim) if &claim.caller == caller => {
                    claim.cancelled = true;
                    claim.owner_notify.notify_one();
                }
                _ => {}
            }
            index += 1;
        }
        for claim in self.active.iter_mut().chain(self.on_load.iter_mut()) {
            if &claim.caller == caller {
                claim.cancelled = true;
                claim.owner_notify.notify_one();
            }
        }
        self.notify_front();
    }
}

impl Drop for CodeOperationQueue {
    fn drop(&mut self) {
        self.prepared.cancelled.store(true, Ordering::Release);
    }
}

impl Default for CodeOperationQueue {
    fn default() -> Self {
        Self::new(
            #[cfg(feature = "test-observability")]
            Arc::new(CodeServiceObservation::default()),
        )
    }
}

/// The per-scheduler submission end installed in `ProcessBifCtx`.
pub(crate) struct SchedulerCodeService {
    owner: SchedulerId,
    queue: Arc<Mutex<CodeOperationQueue>>,
    pending: Arc<std::sync::atomic::AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
    #[cfg(feature = "test-observability")]
    observation: Arc<CodeServiceObservation>,
}

impl SchedulerCodeService {
    pub(crate) fn new(
        owner: SchedulerId,
        queue: Arc<Mutex<CodeOperationQueue>>,
        pending: Arc<std::sync::atomic::AtomicBool>,
        notify: Arc<tokio::sync::Notify>,
        #[cfg(feature = "test-observability")] observation: Arc<CodeServiceObservation>,
    ) -> Self {
        Self {
            owner,
            queue,
            pending,
            notify,
            #[cfg(feature = "test-observability")]
            observation,
        }
    }

    fn submit_inner(
        &self,
        caller: DreamPid,
        operation: CodeServiceOperation,
        load_binary_purge: Option<dreamvm_interp::LoadBinaryPurgeService>,
    ) -> TrapFuture {
        #[cfg(feature = "test-observability")]
        let observation = self.observation.begin_submission(&operation);
        if let Some(control) = load_binary_purge.as_ref() {
            control.install_notify(Arc::clone(&self.notify));
        }
        let (reply, receive) = tokio::sync::oneshot::channel();
        {
            let mut queue = self
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            queue.push(
                caller,
                self.owner,
                operation,
                load_binary_purge,
                reply,
                Arc::clone(&self.notify),
                #[cfg(feature = "test-observability")]
                observation,
            );
            self.pending
                .store(true, std::sync::atomic::Ordering::Release);
        }
        self.notify.notify_one();
        Box::pin(async move {
            // Trap futures are polled manually by the VM scheduler, not by a
            // Tokio task. Inspect the channel directly so cooperative budget
            // cannot strand a ready completion.
            let mut receive = receive;
            let received = std::future::poll_fn(move |_cx| match receive.try_recv() {
                Ok(reply) => std::task::Poll::Ready(Some(reply)),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => std::task::Poll::Pending,
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    std::task::Poll::Ready(None)
                }
            })
            .await;
            match received {
                Some(reply) => {
                    let TrapCompletion::Resume(recipe) = reply.completion;
                    TrapCompletion::Resume(dreamvm_error::resume::with_reductions(
                        recipe,
                        reply.reductions,
                    ))
                }
                None => selected_code_completion(Err(code_service_exception("cancelled"))),
            }
        })
    }
}

impl CodeService for SchedulerCodeService {
    fn submit(&self, caller: DreamPid, operation: CodeServiceOperation) -> TrapFuture {
        self.submit_inner(caller, operation, None)
    }

    fn submit_load_binary(
        &self,
        caller: DreamPid,
        module: Atom,
        filename: LoadedFilename,
        binary: CodeServiceBinary,
    ) -> (dreamvm_interp::LoadBinaryPurgeClient, TrapFuture) {
        let (client, service) = dreamvm_interp::load_binary_purge_control(module.clone());
        let future = self.submit_inner(
            caller,
            CodeServiceOperation::LoadBinary {
                module,
                filename,
                binary,
            },
            Some(service),
        );
        (client, future)
    }
}

#[derive(Clone)]
pub(crate) struct PreparedCandidate {
    module: Atom,
    candidate: Arc<DreamModule>,
    info: LoadedModuleInfo,
    source: LoadedFilename,
    line_breakpoint_instrumented: Option<bool>,
    coverage_mode: Option<dreamvm_term::CoverageMode>,
}

// Portable candidates carry no VM atom admission, literal activation or code
// publication. Bound retained entries and background concurrency per VM.
/// Core Elixir CLI candidates, resolved through the current code path.
#[doc(hidden)]
pub const ELIXIR_STARTUP_PREWARM_COHORT: &[&str] = &[
    // Heaviest IR/literal modules & immediate Elixir boot spine first:
    "unicode_util",
    "elixir_parser",
    "elixir_expand",
    "Elixir.Enum",
    "Elixir.Kernel",
    "erl_scan",
    "elixir_tokenizer",
    "epp",
    "string",
    "Elixir.Code",
    "Elixir.Kernel.CLI",
    "Elixir.Module.ParallelChecker",
    // Core `:elixir` application & compiler/eval support:
    "elixir_config",
    "elixir_sup",
    "elixir_code_server",
    "elixir_erl",
    "elixir_erl_pass",
    "elixir_erl_clauses",
    "elixir_erl_var",
    "elixir_dispatch",
    "elixir_env",
    "elixir_utils",
    "elixir_interpolation",
    "elixir_aliases",
    "elixir_rewrite",
    "elixir_fn",
    "elixir_clauses",
    "elixir_def",
    "elixir_overridable",
    "elixir_import",
    // Standard Elixir runtime & Logger startup modules:
    "Elixir.Application",
    "Elixir.Supervisor",
    "Elixir.Supervisor.Default",
    "Elixir.Keyword",
    "Elixir.Access",
    "Elixir.Map",
    "Elixir.List",
    "Elixir.List.Chars",
    "Elixir.String.Chars",
    "Elixir.Inspect",
    "Elixir.Inspect.Algebra",
    "Elixir.Inspect.Opts",
    "Elixir.Macro",
    "Elixir.URI",
    "Elixir.Path",
    "Elixir.System",
    "Elixir.IO",
    "Elixir.IO.ANSI",
    "Elixir.Process",
    "Elixir.GenServer",
    "Elixir.Registry",
    "Elixir.Logger",
    "Elixir.Logger.App",
    "Elixir.Logger.Formatter",
    "Elixir.Logger.Utils",
    "Elixir.Regex",
    "re",
    "ordsets",
    "eval_bits",
    "erl_anno",
    "erl_internal",
    // CLI evaluation and protocol dispatch demand these after application boot.
    "elixir",
    "Elixir.Macro.Env",
    "Elixir.String.Tokenizer",
    "Elixir.List.Chars.List",
    // Kernel startup consumes these through its original demand-load requests.
    // Portable preparation can finish while earlier boot instructions execute.
    "logger_proxy",
    "logger_olp",
    "queue",
    "proplists",
    "os",
    "peer",
    "beam_lib",
    "binary",
    "gb_sets",
    "gb_trees",
    "unicode",
    "erl_features",
    "standard_error",
    "supervisor_bridge",
    "prim_tty",
    "inet_db",
    "inet_config",
    "inet_udp",
    "inet",
    "inet_parse",
    "rpc",
    "net_kernel",
    "global",
    "rand",
    "erl_distribution",
    "maps",
    "global_group",
    "erpc",
    "user_sup",
    "io",
    "group",
    "logger_sup",
    "logger_handler_watcher",
    "kernel_config",
    "kernel_refc",
    "erl_signal_handler",
    "logger_formatter",
    "logger_std_h",
    "logger_h_common",
];

const PREWARM_DIRECTORY_LIMIT: usize = 256;
const PREWARM_CANDIDATE_LIMIT: usize = 1024;
const PREWARM_SOURCE_BYTES_LIMIT: usize = 32 * 1024 * 1024;
const PREWARM_WORKERS: usize = 4;
static PREWARM_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[derive(Clone, PartialEq, Eq)]
struct PreparedDirectorySource {
    archive: Option<dreamvm_code_server::EmbeddedArchive>,
    dir: PathBuf,
}

struct PreparedDirectory {
    source: PreparedDirectorySource,
    entries: HashMap<String, Arc<PreparedModuleSlot>>,
}

// Metadata alone cannot prove freshness: equal-length replacement bytes can
// retain an mtime. Filesystem hits also read and compare the exact source.
struct PreparedFileSnapshot {
    len: u64,
    modified: std::time::SystemTime,
    bytes: Vec<u8>,
}

pub(crate) struct PreparedModuleSlot {
    source: PreparedDirectorySource,
    filename: PathBuf,
    ready: OnceLock<(PreparedCandidate, Option<PreparedFileSnapshot>)>,
}

impl PreparedModuleSlot {
    pub(crate) fn ready(&self) -> Option<PreparedCandidate> {
        let (candidate, snapshot) = self.ready.get()?;
        if let Some(snapshot) = snapshot {
            let metadata = std::fs::metadata(&self.filename).ok()?;
            if metadata.len() != snapshot.len || metadata.modified().ok()? != snapshot.modified {
                return None;
            }
            if std::fs::read(&self.filename).ok()? != snapshot.bytes {
                return None;
            }
        }
        Some(candidate.clone())
    }

    pub(crate) fn retain_embedded(&self, candidate: PreparedCandidate) {
        if self.source.archive.is_some()
            && matches!(&candidate.source, LoadedFilename::Path(path) if path == &self.filename)
        {
            let _ = self.ready.set((candidate, None));
        }
    }
}

struct PrewarmJob {
    module: String,
    slot: Arc<PreparedModuleSlot>,
}

#[derive(Default)]
struct PreparedModuleState {
    directories: Vec<PreparedDirectory>,
    pending: VecDeque<PrewarmJob>,
    candidates: usize,
    source_bytes: usize,
    workers: usize,
}

#[derive(Default)]
pub(crate) struct PreparedModuleCache {
    state: Mutex<PreparedModuleState>,
    populated: AtomicBool,
    elixir_prewarmed: AtomicBool,
    cancelled: Arc<AtomicBool>,
}

// A worker never retains the VM's queue or a strong cache handle while parsing
// or lowering. Teardown cancels queued work immediately; an in-flight pure
// preparation may finish, but cannot publish code or claim another job.
struct PrewarmWorker(std::sync::Weak<PreparedModuleCache>);

impl Drop for PrewarmWorker {
    fn drop(&mut self) {
        if let Some(cache) = self.0.upgrade() {
            cache
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .workers -= 1;
        }
        PREWARM_ACTIVE.fetch_sub(1, Ordering::Release);
    }
}

impl PreparedModuleCache {
    #[cfg(test)]
    pub(crate) fn assert_no_prewarm_for_test(&self) {
        assert!(!self.populated.load(Ordering::Acquire));
        assert!(!self.elixir_prewarmed.load(Ordering::Acquire));
        let state = self.state.lock().unwrap();
        assert_eq!(state.candidates, 0);
        assert_eq!(state.workers, 0);
        assert!(state.pending.is_empty());
        assert!(state.directories.is_empty());
    }

    pub(crate) fn ready_embedded(
        &self,
        path: &CodePath,
        module: &Atom,
    ) -> Option<PreparedCandidate> {
        if !self.populated.load(Ordering::Acquire) || self.cancelled.load(Ordering::Acquire) {
            return None;
        }
        let (archive, filename) = path.selected_embedded_module(module)?;
        // Directory discovery and worker admission may be busy on another
        // thread. A scheduler fast probe never waits behind that work.
        let state = self.state.try_lock().ok()?;
        let directory = state.directories.iter().find(|entry| {
            entry.source.archive.as_ref() == Some(&archive)
                && Some(entry.source.dir.as_path()) == filename.parent()
        })?;
        directory.entries.get(module.as_str())?.ready()
    }

    /// Resolve only the selected source. Loose user directories are demand-only.
    fn selected_source(
        path: &CodePath,
        module: &Atom,
    ) -> Option<(PreparedDirectorySource, PathBuf)> {
        let (archive, filename) = match path.selected_embedded_module(module) {
            Some((archive, filename)) => (Some(archive), filename),
            None => {
                let filename = path.which(module)?;
                let dir = filename.parent()?;
                if dir.file_name()? != "ebin"
                    || dir.parent()?.parent()?.file_name()? != "lib"
                    || !filename.is_file()
                {
                    return None;
                }
                (None, filename)
            }
        };
        let source = PreparedDirectorySource {
            archive,
            dir: filename.parent()?.to_path_buf(),
        };
        Some((source, filename))
    }

    /// Demand lookups never enumerate siblings, insert slots or start workers.
    pub(crate) fn lookup_slot(
        &self,
        path: &CodePath,
        module: &Atom,
    ) -> Option<Arc<PreparedModuleSlot>> {
        if !self.populated.load(Ordering::Acquire) || self.cancelled.load(Ordering::Acquire) {
            return None;
        }
        let (source, _) = Self::selected_source(path, module)?;
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.cancelled.load(Ordering::Acquire) {
            return None;
        }
        state
            .directories
            .iter()
            .find(|entry| entry.source == source)?
            .entries
            .get(module.as_str())
            .cloned()
    }

    // Launcher paths put Elixir ahead of OTP kernel; ordinary Erlang paths
    // put kernel first even when Elixir is available for later demand loads.
    fn code_path_leads_with_elixir(path: &CodePath) -> bool {
        for entry in path.get_path() {
            if entry.file_name().is_none_or(|name| name != "ebin") {
                continue;
            }
            let Some(app) = entry.parent().and_then(|parent| parent.file_name()) else {
                continue;
            };
            let Some(app) = app.to_str() else {
                continue;
            };
            if app == "elixir" || app.starts_with("elixir-") {
                return true;
            }
            if app == "kernel" || app.starts_with("kernel-") {
                return false;
            }
        }
        false
    }

    pub(crate) fn maybe_prewarm_for_boot_path(
        self: &Arc<Self>,
        path: &CodePath,
        bif_table: &Arc<dreamvm_bif_erlang::BifTable>,
    ) {
        if Self::code_path_leads_with_elixir(path)
            && !self.elixir_prewarmed.swap(true, Ordering::AcqRel)
        {
            self.prewarm_modules(path, ELIXIR_STARTUP_PREWARM_COHORT, bif_table);
        }
    }

    pub(crate) fn maybe_prewarm_for_trigger(
        self: &Arc<Self>,
        path: &CodePath,
        module: &Atom,
        bif_table: &Arc<dreamvm_bif_erlang::BifTable>,
    ) {
        if module.as_str() == "elixir" && !self.elixir_prewarmed.swap(true, Ordering::AcqRel) {
            self.prewarm_modules(path, ELIXIR_STARTUP_PREWARM_COHORT, bif_table);
        }
    }

    /// Queue only explicitly requested members, preserving boot-critical order.
    pub(crate) fn prewarm_modules(
        self: &Arc<Self>,
        path: &CodePath,
        names: &[&str],
        bif_table: &Arc<dreamvm_bif_erlang::BifTable>,
    ) {
        if self.cancelled.load(Ordering::Acquire) {
            return;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.cancelled.load(Ordering::Acquire) {
            return;
        }
        for name in names {
            if state.candidates == PREWARM_CANDIDATE_LIMIT {
                break;
            }
            let Ok(module) = Atom::from_utf8(name.as_bytes()) else {
                continue;
            };
            let Some((source, filename)) = Self::selected_source(path, &module) else {
                continue;
            };
            let index = match state
                .directories
                .iter()
                .position(|entry| entry.source == source)
            {
                Some(index) => index,
                None => {
                    state.directories.push(PreparedDirectory {
                        source: source.clone(),
                        entries: HashMap::new(),
                    });
                    state.directories.len() - 1
                }
            };
            let directory = &mut state.directories[index];
            if directory.entries.len() == PREWARM_DIRECTORY_LIMIT
                || directory.entries.contains_key(*name)
            {
                continue;
            }
            let slot = Arc::new(PreparedModuleSlot {
                source,
                filename,
                ready: OnceLock::new(),
            });
            directory
                .entries
                .insert((*name).to_owned(), Arc::clone(&slot));
            state.candidates += 1;
            state.pending.push_back(PrewarmJob {
                module: (*name).to_owned(),
                slot,
            });
            self.populated.store(true, Ordering::Release);
        }
        self.start_workers(&mut state, bif_table);
    }

    fn start_workers(
        self: &Arc<Self>,
        state: &mut PreparedModuleState,
        bif_table: &Arc<dreamvm_bif_erlang::BifTable>,
    ) {
        while state.workers < PREWARM_WORKERS && state.workers < state.pending.len() {
            // Also bound all short-lived VMs together: cancellation never
            // creates an unbounded tail of still-finishing worker threads.
            if PREWARM_ACTIVE
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                    (active < PREWARM_WORKERS).then_some(active + 1)
                })
                .is_err()
            {
                break;
            }
            let cache = Arc::downgrade(self);
            let cancelled = Arc::clone(&self.cancelled);
            let bif_table = Arc::clone(bif_table);
            let allocation = dreamvm_alloc::capture_context();
            let worker = std::thread::Builder::new()
                .name("dreamvm-code-prewarm".into())
                .spawn(move || {
                    dreamvm_alloc::use_thread_caches();
                    let _worker = PrewarmWorker(cache.clone());
                    let _allocation = allocation
                        .as_ref()
                        .map(dreamvm_alloc::AccountingContext::enter);
                    loop {
                        if cancelled.load(Ordering::Acquire) {
                            return;
                        }
                        let Some(owner) = cache.upgrade() else {
                            return;
                        };
                        let mut state = owner
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let job = state.pending.pop_front();
                        drop(state);
                        drop(owner);
                        let Some(job) = job else {
                            return;
                        };
                        if cancelled.load(Ordering::Acquire) {
                            return;
                        }
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            Self::prepare_sibling(job, &bif_table, &cancelled, &cache);
                        }));
                    }
                });
            if worker.is_err() {
                PREWARM_ACTIVE.fetch_sub(1, Ordering::Release);
                break;
            }
            state.workers += 1;
        }
    }

    fn prepare_sibling(
        job: PrewarmJob,
        bif_table: &dreamvm_bif_erlang::BifTable,
        cancelled: &AtomicBool,
        cache: &std::sync::Weak<PreparedModuleCache>,
    ) {
        if job.slot.ready.get().is_some() {
            return;
        }
        let (bytes, snapshot) = if let Some(archive) = &job.slot.source.archive {
            let Some(bytes) = archive.read_module_bytes(&job.slot.source.dir, &job.module) else {
                return;
            };
            (bytes, None)
        } else {
            let Ok(before) = std::fs::metadata(&job.slot.filename) else {
                return;
            };
            // Keep each speculative read under the archive entry bound too.
            if before.len() > PREWARM_SOURCE_BYTES_LIMIT as u64 {
                return;
            }
            use std::io::Read;
            let Ok(file) = std::fs::File::open(&job.slot.filename) else {
                return;
            };
            let mut bytes = Vec::new();
            if file
                .take(PREWARM_SOURCE_BYTES_LIMIT as u64 + 1)
                .read_to_end(&mut bytes)
                .is_err()
                || bytes.len() > PREWARM_SOURCE_BYTES_LIMIT
            {
                return;
            }
            let Ok(after) = std::fs::metadata(&job.slot.filename) else {
                return;
            };
            let (Ok(modified), Ok(after_modified)) = (before.modified(), after.modified()) else {
                return;
            };
            if before.len() != after.len()
                || modified != after_modified
                || after.len() != bytes.len() as u64
            {
                return;
            }
            let snapshot = PreparedFileSnapshot {
                len: after.len(),
                modified,
                bytes: bytes.clone(),
            };
            (bytes, Some(snapshot))
        };
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        let Some(owner) = cache.upgrade() else {
            return;
        };
        let mut state = owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(source_bytes) = state.source_bytes.checked_add(bytes.len()) else {
            return;
        };
        if source_bytes > PREWARM_SOURCE_BYTES_LIMIT {
            return;
        }
        state.source_bytes = source_bytes;
        drop(state);
        drop(owner);
        let Ok(module) = Atom::from_utf8(job.module.as_bytes()) else {
            return;
        };
        let resolved = dreamvm_code_server::ResolvedModule::raw(job.slot.filename.clone(), bytes);
        let Ok(prepared) =
            dreamvm_code_server::prepare_resolved_module(&module, &resolved, bif_table)
        else {
            return;
        };
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        let candidate = PreparedCandidate {
            module,
            candidate: Arc::new(prepared.module),
            info: prepared.info,
            source: LoadedFilename::Path(job.slot.filename.clone()),
            line_breakpoint_instrumented: None,
            coverage_mode: None,
        };
        let _ = job.slot.ready.set((candidate, snapshot));
    }
}

impl PreparedCandidate {
    pub(crate) fn into_autoload(self) -> crate::autoload::PreparedModule {
        crate::autoload::PreparedModule {
            candidate: self.candidate,
            info: self.info,
            source: Some(self.source),
        }
    }

    pub(crate) fn from_autoload(
        module: Atom,
        prepared: &crate::autoload::PreparedModule,
    ) -> Option<Self> {
        Some(Self {
            module,
            candidate: Arc::clone(&prepared.candidate),
            info: prepared.info.clone(),
            source: prepared.source.clone()?,
            line_breakpoint_instrumented: None,
            coverage_mode: None,
        })
    }
}

struct StagedCodeCandidate {
    module: Atom,
    token: StagedModuleToken,
    activated: Arc<ActivatedExecutionModule>,
    on_load: Option<ActivatedOnLoadHook>,
}

pub(super) struct AutoloadStagedCandidate {
    pub(super) module: Atom,
    pub(super) token: StagedModuleToken,
    pub(super) activated: Arc<ActivatedExecutionModule>,
    pub(super) has_on_load: bool,
}

pub(super) enum AutoloadActivationAttempt {
    Staged(AutoloadStagedCandidate),
    Retry(ModuleActivationRetryFuture),
    Rejected(String),
}

#[derive(Clone, Copy)]
struct PreparedOnLoadHook {
    function: dreamvm_ir::ModuleAtomIndex,
    entry_ip: usize,
}

#[derive(Clone)]
struct ActivatedOnLoadHook {
    function: AtomIndex,
    entry_ip: usize,
}

pub(super) type ModuleActivationRetryFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

pub(crate) enum SingleLoadKind {
    Ensure,
    /// `code:load_file/1` and `code:load_abs/1`, which preserve `not_purged`.
    Load,
    /// `code:load_binary/3`, whose validated candidate may request hard purge.
    LoadBinaryAutoPurge,
}

// Speculative preparation may finish out of order. Admission, reduction
// receipts, hooks and publication still walk the authored script prefix.
pub(crate) struct BootLoadState {
    remaining: VecDeque<(Atom, Result<Option<PreparedCandidate>, &'static str>)>,
    ready: Vec<PreparedCandidate>,
    positions: Vec<dreamvm_code_server::BootLoadPosition>,
    reductions: u32,
}

pub(crate) enum PreparedCodeOperation {
    BootMany(BootLoadState),
    Reply(CodeServiceReply),
    Single {
        kind: SingleLoadKind,
        candidate: PreparedCandidate,
        reductions: u32,
    },
    EnsureMany {
        candidates: Vec<PreparedCandidate>,
        errors: Vec<(Atom, &'static str)>,
        reductions: u32,
    },
    Atomic {
        candidates: Vec<PreparedCandidate>,
        reductions: u32,
    },
    Finish {
        candidates: Vec<PreparedCandidate>,
        claim: dreamvm_bif_erlang::prepared_code::PreparedCodeBatchClaim,
        reductions: u32,
    },
    FinishAfterOnLoad {
        module: Atom,
    },
    StickDir {
        modules: Vec<Atom>,
        stick: bool,
        reductions: u32,
    },
    StickModule {
        module: Atom,
        stick: bool,
        reductions: u32,
    },
    Delete {
        module: Atom,
        raw: bool,
        reductions: u32,
    },
    AddPath {
        path: std::path::PathBuf,
        prepend: bool,
        reductions: u32,
    },
    AddPaths {
        paths: Vec<std::path::PathBuf>,
        prepend: bool,
        reductions: u32,
    },
    ReplacePath {
        application: String,
        path: std::path::PathBuf,
        reductions: u32,
    },
    DelPath {
        target: String,
        reductions: u32,
    },
    SetPath {
        paths: Vec<std::path::PathBuf>,
        reductions: u32,
    },
}

#[cfg(feature = "test-observability")]
fn prepared_module_count(operation: &Result<PreparedCodeOperation, String>) -> usize {
    match operation {
        Ok(PreparedCodeOperation::BootMany(state)) => state
            .remaining
            .iter()
            .filter(|(_, result)| matches!(result, Ok(Some(_))))
            .count(),
        Ok(PreparedCodeOperation::Single { .. }) => 1,
        Ok(PreparedCodeOperation::EnsureMany { candidates, .. })
        | Ok(PreparedCodeOperation::Atomic { candidates, .. })
        | Ok(PreparedCodeOperation::Finish { candidates, .. }) => candidates.len(),
        Ok(
            PreparedCodeOperation::Reply(_)
            | PreparedCodeOperation::FinishAfterOnLoad { .. }
            | PreparedCodeOperation::StickDir { .. }
            | PreparedCodeOperation::StickModule { .. }
            | PreparedCodeOperation::AddPath { .. }
            | PreparedCodeOperation::AddPaths { .. }
            | PreparedCodeOperation::ReplacePath { .. }
            | PreparedCodeOperation::DelPath { .. }
            | PreparedCodeOperation::SetPath { .. }
            | PreparedCodeOperation::Delete { .. },
        )
        | Err(_) => 0,
    }
}

pub(crate) struct CodeOperationPrepared {
    pub(crate) id: OperationId,
    pub(crate) result: Result<PreparedCodeOperation, String>,
}

struct ActiveOperation {
    id: OperationId,
    reply: Option<tokio::sync::oneshot::Sender<CodeServiceReply>>,
    load_binary_purge: Option<dreamvm_interp::LoadBinaryPurgeService>,
    origin_notify: Arc<tokio::sync::Notify>,
    boot_origin: Option<dreamvm_interp::BootLoadOrigin>,
    boot_position: Option<dreamvm_code_server::BootLoadPosition>,
    boot_batch_positions: Vec<dreamvm_code_server::BootLoadPosition>,
    boot_reductions: u32,
    phase: ActivePhase,
    permission: Option<dreamvm_code_server::CodePermission>,
    #[cfg(feature = "test-observability")]
    observation: CodeServiceObservationTicket,
    #[cfg(feature = "test-observability")]
    apply_timer: Option<dreamvm_interp::code_service_observation::CodeServiceTimer>,
}

enum ActivePhase {
    Preparing,

    PreparingFinishLoading,
    AwaitingModuleActivation {
        retry: ModuleActivationRetryFuture,
        pending: PendingActivation,
    },
    AwaitingLoadBinaryPurge {
        candidate: PreparedCandidate,
        reductions: u32,
    },
    AwaitingOnLoadCoordinator {
        candidate: Arc<StagedModuleToken>,
        runner: Option<DreamPid>,
        module: Atom,
        continuation: OnLoadContinuation,
        reductions: u32,
        terminal: Option<dreamvm_interp::OnLoadCoordinatorPhase>,
    },
}

enum PendingActivation {
    BootMany(BootLoadState),
    OnLoadTerminal {
        candidate: Arc<StagedModuleToken>,
        runner: Option<DreamPid>,
        module: Atom,
        continuation: OnLoadContinuation,
        reductions: u32,
        phase: dreamvm_interp::OnLoadCoordinatorPhase,
    },
    Prepared {
        operation: PreparedCodeOperation,
    },
    Single {
        kind: SingleLoadKind,
        candidate: PreparedCandidate,
        reductions: u32,
    },
    EnsureMany {
        candidates: Vec<PreparedCandidate>,
        errors: Vec<(Atom, &'static str)>,
        reductions: u32,
    },
    EnsureHooks {
        remaining: VecDeque<PreparedCandidate>,
        errors: Vec<(Atom, &'static str)>,
        reductions: u32,
    },
    Atomic {
        candidates: Vec<PreparedCandidate>,
        reductions: u32,
    },
    Finish {
        candidates: Vec<PreparedCandidate>,
        claim: dreamvm_bif_erlang::prepared_code::PreparedCodeBatchClaim,
        reductions: u32,
    },
    StickDir {
        modules: Vec<Atom>,
        stick: bool,
        reductions: u32,
    },
    StickModule {
        module: Atom,
        stick: bool,
        reductions: u32,
    },
    Delete {
        module: Atom,
        raw: bool,
        reductions: u32,
    },
}

enum ModuleActivationAttempt<T> {
    Staged(T),
    Retry(ModuleActivationRetryFuture),
    Rejected(Vec<StageModuleError>),
    #[cfg(target_pointer_width = "64")]
    Failed(CodeServiceOutcome),
}

fn module_activation_retry_future(retry: ModuleActivationRetry) -> ModuleActivationRetryFuture {
    Box::pin(async move {
        let _ = retry.wait().await;
    })
}

enum OnLoadContinuation {
    BootMany {
        module: Atom,
        state: BootLoadState,
    },
    Single {
        success: CodeServiceValue,
        failure: CodeServiceValue,
    },
    EnsureMany {
        module: Atom,
        remaining: VecDeque<PreparedCandidate>,
        errors: Vec<(Atom, &'static str)>,
    },
}

pub(super) type CodeServiceOutcome = Result<CodeServiceValue, CodeServiceFailure>;

#[derive(Debug)]
pub(super) enum CodeServiceValue {
    Owned(OwnedTerm),
    Atom(Atom),
    Charlist(Vec<u32>),
    ObjectCode {
        module: Atom,
        bytes: Vec<u8>,
        filename: Vec<u32>,
    },
    IntegerList(Vec<num_bigint::BigInt>),
    Tuple2Atoms {
        first: Atom,
        second: Atom,
    },
    AllAvailable(Vec<CodeAvailableEntry>),
    LoadedFile(CodeFilename),
    ModuleStatuses(Vec<(Atom, Atom)>),
    AtomList(Vec<Atom>),
    ReleaseInstallCheck {
        decision: Atom,
        vsn: Vec<u32>,
    },
    ErrorList(Vec<(Atom, Atom)>),
    ModuleException {
        tag: Atom,
        modules: Vec<Atom>,
    },
    NativeImports(Vec<NativeImportMfa>),
}

#[derive(Debug)]
pub(super) struct CodeAvailableEntry {
    name: String,
    filename: CodeFilename,
    loaded: bool,
}

#[derive(Debug)]
pub(super) enum CodeFilename {
    Owned(OwnedTerm),
    OwnedRole(usize),
    Atom(Atom),
    Charlist(Vec<u32>),
    IntegerList(Vec<num_bigint::BigInt>),
}

#[derive(Debug)]
pub(super) struct NativeImportMfa {
    module: Atom,
    function: Atom,
    arity: i64,
}

#[derive(Debug)]
pub(super) struct CodeServiceFailure {
    class: Class,
    reason: CodeServiceValue,
}

fn code_atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("code-service atom")
}

fn atom(name: &str) -> CodeServiceValue {
    CodeServiceValue::Atom(code_atom(name))
}

fn atom_value(value: Atom) -> CodeServiceValue {
    CodeServiceValue::Atom(value)
}

fn charlist(value: &str) -> CodeServiceValue {
    CodeServiceValue::Charlist(
        value
            .as_bytes()
            .iter()
            .map(|byte| u32::from(*byte))
            .collect(),
    )
}

fn integer_list(items: Vec<num_bigint::BigInt>) -> CodeServiceValue {
    CodeServiceValue::IntegerList(items)
}

fn tuple2_atoms(first: Atom, second: Atom) -> CodeServiceValue {
    CodeServiceValue::Tuple2Atoms { first, second }
}

fn code_error(reason: &str) -> CodeServiceValue {
    tuple2_atoms(code_atom("error"), code_atom(reason))
}

fn module_success(module: Atom) -> CodeServiceValue {
    tuple2_atoms(code_atom("module"), module)
}

fn stage_module_error_reason(error: &StageModuleError) -> &'static str {
    match error {
        StageModuleError::CodeServerClosed
        | StageModuleError::ActivationStorage
        | StageModuleError::GenerationExhausted { .. } => "system_limit",
        StageModuleError::ModuleNameMismatch { .. } | StageModuleError::ActivationImage { .. } => {
            "badfile"
        }
        StageModuleError::DuplicateModule { .. } => "duplicated",
        StageModuleError::ActivationReserved { .. } => {
            unreachable!("activation reservations are scheduler retry state")
        }
        StageModuleError::NifLoadInFlight { .. }
        | StageModuleError::PublicationInFlight { .. }
        | StageModuleError::PendingCandidate { .. } => "pending_on_load",
        StageModuleError::StickyDirectory { .. } => "sticky_directory",
        StageModuleError::NotPurged { .. } => "not_purged",
    }
}

fn stage_module_error_module(error: &StageModuleError) -> Option<&Atom> {
    match error {
        StageModuleError::CodeServerClosed | StageModuleError::ActivationStorage => None,
        StageModuleError::ModuleNameMismatch { expected, .. } => Some(expected),
        StageModuleError::ActivationImage { module }
        | StageModuleError::DuplicateModule { module }
        | StageModuleError::ActivationReserved { module }
        | StageModuleError::NifLoadInFlight { module }
        | StageModuleError::PublicationInFlight { module }
        | StageModuleError::StickyDirectory { module }
        | StageModuleError::NotPurged { module }
        | StageModuleError::PendingCandidate { module }
        | StageModuleError::GenerationExhausted { module } => Some(module),
    }
}

fn stage_module_error_is_system_limit(error: &StageModuleError) -> bool {
    matches!(
        error,
        StageModuleError::CodeServerClosed
            | StageModuleError::ActivationStorage
            | StageModuleError::GenerationExhausted { .. }
    )
}

fn single_stage_error(error: &StageModuleError) -> CodeServiceOutcome {
    if stage_module_error_is_system_limit(error) {
        Err(system_limit_code_service_failure())
    } else {
        Ok(code_error(stage_module_error_reason(error)))
    }
}

fn atomic_stage_errors(errors: Vec<StageModuleError>) -> CodeServiceOutcome {
    if errors.iter().any(stage_module_error_is_system_limit) {
        return Err(system_limit_code_service_failure());
    }
    Ok(error_list(
        errors
            .into_iter()
            .map(|error| {
                (
                    stage_module_error_module(&error)
                        .expect("a non-resource activation error names its module")
                        .clone(),
                    stage_module_error_reason(&error),
                )
            })
            .collect(),
    ))
}

fn finish_loading_stage_errors(errors: Vec<StageModuleError>) -> CodeServiceOutcome {
    let selected_reason = [
        "pending_on_load",
        "sticky_directory",
        "duplicated",
        "not_purged",
        "badfile",
        "system_limit",
    ]
    .into_iter()
    .find(|reason| {
        errors
            .iter()
            .any(|error| stage_module_error_reason(error) == *reason)
    })
    .expect("a rejected activation batch retains at least one error");
    if selected_reason == "system_limit" {
        return Err(system_limit_code_service_failure());
    }
    let mut modules = Vec::new();
    for error in &errors {
        if stage_module_error_reason(error) == selected_reason {
            let module = stage_module_error_module(error)
                .expect("a non-resource activation error names its module");
            modules.push(module.clone());
        }
    }
    Ok(module_exception(selected_reason, modules))
}

fn repeated_modules<'a>(modules: impl IntoIterator<Item = &'a Atom>) -> Vec<Atom> {
    let mut seen = Vec::new();
    let mut repeated = Vec::new();
    for module in modules {
        if seen.contains(&module) {
            repeated.push(module.clone());
        } else {
            seen.push(module);
        }
    }
    repeated
}

#[cfg(target_pointer_width = "64")]
fn module_activation_failure_result(error: &ModuleActivationFailure) -> CodeServiceOutcome {
    match error {
        ModuleActivationFailure::Allocation
        | ModuleActivationFailure::AtomResolution(_)
        | ModuleActivationFailure::Literal(_) => Err(system_limit_code_service_failure()),
        ModuleActivationFailure::TerminalReservation { .. }
        | ModuleActivationFailure::ForeignVmLease
        | ModuleActivationFailure::AtomIdentity => {
            panic!("reserved module activation violated its VM invariant: {error}")
        }
    }
}

fn code_service_exception(reason: &str) -> CodeServiceFailure {
    CodeServiceFailure {
        class: Class::Error,
        reason: tuple2_atoms(code_atom("code_service"), code_atom(reason)),
    }
}

fn badarg_code_service_failure() -> CodeServiceFailure {
    CodeServiceFailure {
        class: Class::Error,
        reason: atom("badarg"),
    }
}

fn system_limit_code_service_failure() -> CodeServiceFailure {
    CodeServiceFailure {
        class: Class::Error,
        reason: atom("system_limit"),
    }
}

/// Whether an operation only reads code state and can therefore run beside an
/// in-flight load rather than queueing behind it.
///
/// Every arm here resolves to [`PreparedCodeOperation::Reply`] inside
/// [`prepare_query`]: it takes no staging token, publishes no generation, and
/// needs no scheduler-side application step, so its answer can go straight back
/// to the caller. `StickDir`, `AddPath`, and `ReplacePath` are deliberately
/// excluded even though `prepare_query` also handles them -- they mutate the
/// code path an in-flight load is resolving against, so they keep their place
/// in the lane.
fn is_concurrent_query(operation: &CodeServiceOperation) -> bool {
    if matches!(operation, CodeServiceOperation::NativeInfo(_)) {
        // An on_load caller may inspect a native PID while the loading lane
        // waits for that caller. Metadata reads must remain independent.
        return true;
    }
    matches!(
        operation,
        CodeServiceOperation::AllAvailable
            | CodeServiceOperation::ModuleStatus(_)
            | CodeServiceOperation::ModifiedModules
            | CodeServiceOperation::IsLoaded(_)
            | CodeServiceOperation::Which(_)
            | CodeServiceOperation::GetObjectCode(_)
            | CodeServiceOperation::WhereIsFile(_)
            | CodeServiceOperation::ReleaseInstallCheck { .. }
    )
}

fn error_list(errors: Vec<(Atom, &'static str)>) -> CodeServiceValue {
    CodeServiceValue::ErrorList(
        errors
            .into_iter()
            .map(|(module, reason)| (module, code_atom(reason)))
            .collect(),
    )
}

fn module_exception(
    tag: &'static str,
    modules: impl IntoIterator<Item = Atom>,
) -> CodeServiceValue {
    CodeServiceValue::ModuleException {
        tag: code_atom(tag),
        modules: modules.into_iter().collect(),
    }
}

fn all_available_value(entries: Vec<(String, LoadedFilename, bool)>) -> CodeServiceValue {
    CodeServiceValue::AllAvailable(
        entries
            .into_iter()
            .map(|(name, filename, loaded)| CodeAvailableEntry {
                name,
                filename: match filename {
                    LoadedFilename::Path(path) => CodeFilename::Charlist(
                        path.to_string_lossy()
                            .as_bytes()
                            .iter()
                            .map(|byte| u32::from(*byte))
                            .collect(),
                    ),
                    LoadedFilename::IntegerList(items) => CodeFilename::IntegerList(items),
                    LoadedFilename::Term(value) => CodeFilename::Owned(value),
                    LoadedFilename::Atom(name) => CodeFilename::Atom(code_atom(&name)),
                },
                loaded,
            })
            .collect(),
    )
}

fn module_statuses_value(statuses: Vec<(Atom, Atom)>) -> CodeServiceValue {
    CodeServiceValue::ModuleStatuses(statuses)
}

fn atom_list_value(atoms: Vec<Atom>) -> CodeServiceValue {
    CodeServiceValue::AtomList(atoms)
}

fn release_install_check_value(mismatch: bool, vsn: &str) -> CodeServiceValue {
    CodeServiceValue::ReleaseInstallCheck {
        decision: code_atom(if mismatch {
            RELEASE_INSTALL_MISMATCH
        } else {
            RELEASE_INSTALL_CONTINUE
        }),
        vsn: vsn.chars().map(u32::from).collect(),
    }
}

fn build_code_charlist<'build, I>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    codepoints: I,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
where
    I: IntoIterator<Item = u32>,
    I::IntoIter: DoubleEndedIterator,
{
    let mut tail = builder.nil()?;
    for codepoint in codepoints.into_iter().rev() {
        let head = builder.small(i64::from(codepoint))?;
        tail = builder.cons(head, tail)?;
    }
    Ok(tail)
}

fn build_code_integer_list<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    integers: Vec<num_bigint::BigInt>,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let mut tail = builder.nil()?;
    for integer in integers.into_iter().rev() {
        let head = builder.bigint(integer)?;
        tail = builder.cons(head, tail)?;
    }
    Ok(tail)
}

fn build_code_atom_list<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    atoms: Vec<Atom>,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let mut tail = builder.nil()?;
    for atom in atoms.into_iter().rev() {
        let head = builder.atom(atom)?;
        tail = builder.cons(head, tail)?;
    }
    Ok(tail)
}

impl CodeFilename {
    fn build_with_roots<'build>(
        self,
        builder: &mut dreamvm_term::TermBuilder<'build>,
        roots: Option<&dreamvm_term::TermBuildRootCohort<'build>>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        match self {
            Self::Owned(_) => Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm),
            Self::OwnedRole(ordinal) => builder.existing(
                roots
                    .and_then(|roots| roots.get(ordinal))
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            ),
            Self::Atom(atom) => builder.atom(atom),
            Self::Charlist(codepoints) => build_code_charlist(builder, codepoints),
            Self::IntegerList(integers) => build_code_integer_list(builder, integers),
        }
    }
}

impl CodeServiceValue {
    fn build<'build>(
        self,
        builder: &mut dreamvm_term::TermBuilder<'build>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        self.build_with_roots(builder, None)
    }

    fn build_with_roots<'build>(
        self,
        builder: &mut dreamvm_term::TermBuilder<'build>,
        roots: Option<&dreamvm_term::TermBuildRootCohort<'build>>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        match self {
            Self::Owned(_) => Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm),
            Self::Atom(atom) => builder.atom(atom),
            Self::Charlist(codepoints) => build_code_charlist(builder, codepoints),
            Self::ObjectCode {
                module,
                bytes,
                filename,
            } => {
                let module = builder.atom(module)?;
                let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                let filename = build_code_charlist(builder, filename)?;
                builder.tuple(&[module, binary, filename])
            }
            Self::IntegerList(integers) => build_code_integer_list(builder, integers),
            Self::Tuple2Atoms { first, second } => {
                let first = builder.atom(first)?;
                let second = builder.atom(second)?;
                builder.tuple(&[first, second])
            }
            Self::LoadedFile(filename) => {
                let tag = builder.atom(code_atom("file"))?;
                let filename = filename.build_with_roots(builder, roots)?;
                builder.tuple(&[tag, filename])
            }
            Self::AllAvailable(entries) => {
                let mut tail = builder.nil()?;
                for entry in entries.into_iter().rev() {
                    let name = build_code_charlist(builder, entry.name.bytes().map(u32::from))?;
                    let filename = entry.filename.build_with_roots(builder, roots)?;
                    let loaded =
                        builder.atom(code_atom(if entry.loaded { "true" } else { "false" }))?;
                    let record = builder.tuple(&[name, filename, loaded])?;
                    tail = builder.cons(record, tail)?;
                }
                Ok(tail)
            }
            Self::ModuleStatuses(statuses) => {
                let mut tail = builder.nil()?;
                for (module, status) in statuses.into_iter().rev() {
                    let module = builder.atom(module)?;
                    let status = builder.atom(status)?;
                    let record = builder.tuple(&[module, status])?;
                    tail = builder.cons(record, tail)?;
                }
                Ok(tail)
            }
            Self::AtomList(atoms) => build_code_atom_list(builder, atoms),
            Self::ReleaseInstallCheck { decision, vsn } => {
                let marker = builder.atom(code_atom(RELEASE_INSTALL_CHECK_MARKER))?;
                let decision = builder.atom(decision)?;
                let vsn = build_code_charlist(builder, vsn)?;
                builder.tuple(&[marker, decision, vsn])
            }
            Self::ErrorList(errors) => {
                let mut tail = builder.nil()?;
                for (module, reason) in errors.into_iter().rev() {
                    let module = builder.atom(module)?;
                    let reason = builder.atom(reason)?;
                    let record = builder.tuple(&[module, reason])?;
                    tail = builder.cons(record, tail)?;
                }
                let error = builder.atom(code_atom("error"))?;
                builder.tuple(&[error, tail])
            }
            Self::ModuleException { tag, modules } => {
                let tag = builder.atom(tag)?;
                let modules = build_code_atom_list(builder, modules)?;
                builder.tuple(&[tag, modules])
            }
            Self::NativeImports(imports) => {
                let mut tail = builder.nil()?;
                for import in imports.into_iter().rev() {
                    let module = builder.atom(import.module)?;
                    let function = builder.atom(import.function)?;
                    let arity = builder.small(import.arity)?;
                    let mfa = builder.tuple(&[module, function, arity])?;
                    tail = builder.cons(mfa, tail)?;
                }
                let native_imports = builder.atom(code_atom("native_imports"))?;
                let details = builder.tuple(&[native_imports, tail])?;
                let error = builder.atom(code_atom("error"))?;
                builder.tuple(&[error, details])
            }
        }
    }
}

struct OwnedCodeCompletion(CodeServiceValue);

impl dreamvm_error::ResumeRecipe for OwnedCodeCompletion {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let Self(mut value) = *self;
        if let CodeServiceValue::Owned(value) = value {
            return context.return_owned_term(value);
        }
        let mut sources = Vec::new();
        let count = match &value {
            CodeServiceValue::LoadedFile(CodeFilename::Owned(_)) => 1,
            CodeServiceValue::AllAvailable(entries) => entries
                .iter()
                .filter(|entry| matches!(entry.filename, CodeFilename::Owned(_)))
                .count(),
            _ => {
                return Err(dreamvm_error::ResumeFailure::new(
                    dreamvm_error::ResumeFailureKind::Build,
                    false,
                ));
            }
        };
        sources.try_reserve_exact(count).map_err(|_| {
            dreamvm_error::ResumeFailure::new(dreamvm_error::ResumeFailureKind::Build, false)
        })?;
        let mut take_filename = |filename: &mut CodeFilename| {
            if matches!(filename, CodeFilename::Owned(_)) {
                let CodeFilename::Owned(source) =
                    std::mem::replace(filename, CodeFilename::OwnedRole(sources.len()))
                else {
                    unreachable!("the selected filename remains owned");
                };
                sources.push(source);
            }
        };
        match &mut value {
            CodeServiceValue::LoadedFile(filename) => take_filename(filename),
            CodeServiceValue::AllAvailable(entries) => {
                for entry in entries {
                    take_filename(&mut entry.filename);
                }
            }
            _ => unreachable!("the selected completion contains owned filenames"),
        }
        context.return_owned_terms_build(sources, move |builder, roots| {
            let result = value.build_with_roots(builder, Some(&roots))?;
            builder.select_result(result)
        })
    }
}

fn selected_code_completion(outcome: CodeServiceOutcome) -> TrapCompletion {
    let recipe = match outcome {
        Ok(value)
            if matches!(
                &value,
                CodeServiceValue::Owned(_) | CodeServiceValue::LoadedFile(CodeFilename::Owned(_))
            ) || matches!(&value, CodeServiceValue::AllAvailable(entries)
                if entries.iter().any(|entry| matches!(entry.filename, CodeFilename::Owned(_)))) =>
        {
            Box::new(OwnedCodeCompletion(value)) as Box<dyn dreamvm_error::ResumeRecipe + Send>
        }
        Ok(value) => dreamvm_error::resume::return_build(move |builder| {
            let value = value.build(builder)?;
            builder.select_result(value)
        }),
        Err(CodeServiceFailure { class, reason }) => {
            dreamvm_error::resume::raise_build(class, move |builder| {
                let reason = reason.build(builder)?;
                builder.select_result(reason)
            })
        }
    };
    TrapCompletion::Resume(recipe)
}

pub(super) fn code_value_is_true(value: &CodeServiceValue) -> bool {
    matches!(value, CodeServiceValue::Atom(atom) if atom.as_str() == "true")
}

fn prepare_candidate(
    module: Atom,
    source: LoadedFilename,
    bytes: &[u8],
    _atom_table: &dreamvm_atom_table::AtomTable,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<PreparedCandidate, &'static str> {
    dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Code, || {
        let repr = dreamvm_loader::parse_beam(bytes).map_err(|_| "badfile")?;
        if repr.name != module {
            return Err("badfile");
        }
        let info = repr.loaded_info();
        let candidate = dreamvm_ir::lower(&repr, bif_table)
            .map(Arc::new)
            .map_err(|_| "badfile")?;
        Ok(PreparedCandidate {
            module,
            candidate,
            info,
            source,
            line_breakpoint_instrumented: None,
            coverage_mode: None,
        })
    })
}

fn resolved_candidate(
    module: Atom,
    path: &CodePath,
    _atom_table: &dreamvm_atom_table::AtomTable,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<PreparedCandidate, &'static str> {
    resolved_candidate_with_slot(module, path, bif_table, None)
}

fn resolved_candidate_with_slot(
    module: Atom,
    path: &CodePath,
    bif_table: &dreamvm_bif_erlang::BifTable,
    slot: Option<Arc<PreparedModuleSlot>>,
) -> Result<PreparedCandidate, &'static str> {
    if let Some(ready) = slot.as_ref().and_then(|slot| slot.ready()) {
        return Ok(ready);
    }
    let result =
        dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Code, || {
            let resolved = path
                .resolve_module(&module)
                .map_err(|_| "nofile")?
                .ok_or("nofile")?;
            let source = LoadedFilename::Path(resolved.filename.clone());
            let prepared =
                dreamvm_code_server::prepare_resolved_module(&module, &resolved, bif_table)
                    .map_err(|_| "badfile")?;
            Ok(PreparedCandidate {
                module,
                candidate: Arc::new(prepared.module),
                info: prepared.info,
                source,
                line_breakpoint_instrumented: None,
                coverage_mode: None,
            })
        });
    if let (Some(slot), Ok(candidate)) = (slot, &result) {
        slot.retain_embedded(candidate.clone());
    }
    result
}

#[derive(Clone)]
struct StatusRecord {
    module: Atom,
    source: Option<LoadedFilename>,
    md5: Option<[u8; 16]>,
}

fn status_records(server: &CodeServer) -> HashMap<Atom, StatusRecord> {
    let mut records = server
        .iter()
        .filter(|(_, entry)| entry.current_module().is_some())
        .map(|(module, entry)| {
            (
                module.clone(),
                StatusRecord {
                    module: module.clone(),
                    source: entry.source_path.clone(),
                    md5: entry.info.as_ref().map(|info| info.md5),
                },
            )
        })
        .collect::<HashMap<_, _>>();
    for module in server.preloaded_names() {
        records
            .entry(module.clone())
            .or_insert_with(|| StatusRecord {
                module: module.clone(),
                source: Some(LoadedFilename::Atom("preloaded".to_owned())),
                md5: None,
            });
    }
    records
}

fn module_status(record: Option<&StatusRecord>, path: &CodePath) -> &'static str {
    let Some(record) = record else {
        return "not_loaded";
    };
    match record.source.as_ref() {
        None => "loaded",
        Some(LoadedFilename::Atom(name)) if name == "cover_compiled" => {
            if path.which(&record.module).is_some() {
                "modified"
            } else {
                "removed"
            }
        }
        Some(LoadedFilename::Atom(_)) => "loaded",
        Some(LoadedFilename::IntegerList(items)) if items.is_empty() => "loaded",
        Some(LoadedFilename::Term(value)) if value.is_portable_nil() => "loaded",
        Some(LoadedFilename::Path(source)) if source.as_os_str().is_empty() => "loaded",
        Some(
            LoadedFilename::Path(_) | LoadedFilename::IntegerList(_) | LoadedFilename::Term(_),
        ) => {
            if path.which(&record.module).is_none() {
                return "removed";
            }
            let disk_md5 = path
                .resolve_module(&record.module)
                .ok()
                .flatten()
                .and_then(|resolved| dreamvm_loader::parse_beam(&resolved.bytes).ok())
                .map(|repr| repr.md5);
            if disk_md5.is_some() && disk_md5 == record.md5 {
                "loaded"
            } else {
                "modified"
            }
        }
    }
}

fn prepare_query(
    operation: CodeServiceOperation,
    native_imports: &dreamvm_nif::imports::NativeImportState,
    code_server: &Arc<Mutex<CodeServer>>,
    path: &CodePath,
    #[cfg(feature = "test-observability")] observation: &CodeServiceObservation,
    #[cfg(feature = "test-observability")]
    observation_kind: dreamvm_interp::code_service_observation::CodeServiceOperationKind,
) -> Option<PreparedCodeOperation> {
    match operation {
        CodeServiceOperation::NativeInfo(resident) => {
            let captured = (|| -> Result<_, std::collections::TryReserveError> {
                let dangling = native_imports.try_dangling_imports()?;
                let mut imports = Vec::new();
                imports.try_reserve_exact(dangling.len())?;
                imports.extend(
                    dangling
                        .into_iter()
                        .map(|reg| (reg.module, reg.function, reg.arity)),
                );
                let guard = code_server_lock!(code_server, observation, observation_kind);
                let observed = guard.observed_nif_interceptions();
                let mut names = Vec::new();
                names.try_reserve_exact(observed.len())?;
                names.extend(observed.iter().copied());
                names.sort_unstable();
                Ok(dreamvm_interp::SelectedNativeInfoMetadata {
                    dangling_imports: imports,
                    nif_interceptions: names,
                })
            })();
            let reply = match captured {
                Ok(metadata) => CodeServiceReply {
                    completion: TrapCompletion::Resume(
                        dreamvm_interp::resume_selected_native_info_lens(Some(resident), metadata),
                    ),
                    reductions: 0,
                },
                Err(_) => code_reply(Err(system_limit_code_service_failure()), 0),
            };
            Some(PreparedCodeOperation::Reply(reply))
        }
        CodeServiceOperation::AllAvailable => {
            let server = code_server_lock!(code_server, observation, observation_kind);
            let mut entries = Vec::new();
            let mut covered = HashSet::new();
            let mut reductions = 0u32;
            for (name, entry) in server
                .iter()
                .filter(|(_, entry)| entry.current_module().is_some())
            {
                reductions = reductions.saturating_add(1);
                let filename = entry
                    .source_path
                    .clone()
                    .unwrap_or_else(|| LoadedFilename::Atom("preloaded".to_owned()));
                covered.insert(name.as_str().to_owned());
                entries.push((name.as_str().to_owned(), filename, true));
            }
            for name in server.preloaded_names() {
                reductions = reductions.saturating_add(1);
                if covered.insert(name.as_str().to_owned()) {
                    entries.push((
                        name.as_str().to_owned(),
                        LoadedFilename::Atom("preloaded".to_owned()),
                        true,
                    ));
                }
            }
            drop(server);
            for directory in path.get_path() {
                let Ok(read_dir) = std::fs::read_dir(directory) else {
                    continue;
                };
                for entry in read_dir.filter_map(Result::ok) {
                    reductions = reductions.saturating_add(1);
                    let file = entry.path();
                    if file.extension().and_then(|ext| ext.to_str()) != Some("beam") {
                        continue;
                    }
                    let Some(name) = file.file_stem().and_then(|stem| stem.to_str()) else {
                        continue;
                    };
                    if covered.insert(name.to_owned()) {
                        entries.push((name.to_owned(), LoadedFilename::Path(file), false));
                    }
                }
            }
            let result = all_available_value(entries);
            Some(PreparedCodeOperation::Reply(code_reply(
                Ok(result),
                reductions,
            )))
        }
        CodeServiceOperation::ModuleStatus(request) => {
            let server = code_server_lock!(code_server, observation, observation_kind);
            let records = status_records(&server);
            drop(server);
            let mut reductions = 0u32;
            let status = |module: &Atom, reductions: &mut u32| {
                *reductions = reductions.saturating_add(1);
                code_atom(module_status(records.get(module), path))
            };
            let result = match request {
                ModuleStatusRequest::One(module) => atom_value(status(&module, &mut reductions)),
                ModuleStatusRequest::Many(modules) => module_statuses_value(
                    modules
                        .into_iter()
                        .map(|module| {
                            let value = status(&module, &mut reductions);
                            (module, value)
                        })
                        .collect(),
                ),
                ModuleStatusRequest::All => module_statuses_value(
                    records
                        .keys()
                        .cloned()
                        .map(|module| {
                            let value = status(&module, &mut reductions);
                            (module, value)
                        })
                        .collect(),
                ),
            };
            Some(PreparedCodeOperation::Reply(code_reply(
                Ok(result),
                reductions,
            )))
        }
        CodeServiceOperation::ModifiedModules => {
            let server = code_server_lock!(code_server, observation, observation_kind);
            let records = status_records(&server);
            drop(server);
            let mut reductions = 0u32;
            let modified = records
                .values()
                .filter(|record| {
                    reductions = reductions.saturating_add(1);
                    module_status(Some(record), path) == "modified"
                })
                .map(|record| record.module.clone())
                .collect::<Vec<_>>();
            let result = atom_list_value(modified);
            Some(PreparedCodeOperation::Reply(code_reply(
                Ok(result),
                reductions,
            )))
        }
        CodeServiceOperation::StickDir { path, stick } => {
            let entries = match std::fs::read_dir(path) {
                Ok(entries) => entries,
                Err(_) => {
                    return Some(PreparedCodeOperation::Reply(code_reply(
                        Ok(atom("error")),
                        0,
                    )));
                }
            };
            let mut reductions = 0u32;
            let modules = entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    reductions = reductions.saturating_add(1);
                    let file = entry.path();
                    (file.extension().and_then(|ext| ext.to_str()) == Some("beam"))
                        .then(|| file.file_stem()?.to_str())
                        .flatten()
                        .and_then(|name| Atom::from_utf8(name.as_bytes()).ok())
                })
                .collect();
            Some(PreparedCodeOperation::StickDir {
                modules,
                stick,
                reductions,
            })
        }
        CodeServiceOperation::StickModule { module, stick } => {
            Some(PreparedCodeOperation::StickModule {
                module,
                stick,
                reductions: 1,
            })
        }
        // `code_server:add_path/6` gates on `check_path/1`, which asks
        // `erl_prim_loader:read_file_info/1` -- archive-aware, so an `.ez`
        // interior or an embedded virtual `ebin` is a directory there.
        // `CodePath::is_valid_path_entry` is that predicate; a bare
        // `Path::is_dir` rejected every archive-resident entry.
        CodeServiceOperation::AddPath {
            path: added,
            prepend,
        } => {
            if !path.is_valid_path_entry(&added) {
                return Some(PreparedCodeOperation::Reply(code_reply(
                    Ok(code_error("bad_directory")),
                    1,
                )));
            }
            Some(PreparedCodeOperation::AddPath {
                path: added,
                prepend,
                reductions: 1,
            })
        }
        CodeServiceOperation::AddPaths {
            paths: candidates,
            prepend,
        } => {
            let mut reductions = 0u32;
            let paths = candidates
                .into_iter()
                .filter(|candidate| {
                    reductions = reductions.saturating_add(1);
                    path.is_valid_path_entry(candidate)
                })
                .collect();
            Some(PreparedCodeOperation::AddPaths {
                paths,
                prepend,
                reductions,
            })
        }
        CodeServiceOperation::ReplacePath {
            application,
            path: replacement,
        } => {
            let basename = replacement.file_name().map(|name| name.to_string_lossy());
            let raw_name = match basename.as_deref() {
                Some("ebin") => replacement
                    .parent()
                    .and_then(|parent| parent.file_name())
                    .map(|name| name.to_string_lossy())
                    .unwrap_or_default(),
                Some(name) => std::borrow::Cow::Borrowed(name),
                None => std::borrow::Cow::Borrowed(""),
            };
            let path_application = raw_name
                .split_once('-')
                .map(|(name, _)| name)
                .unwrap_or(&raw_name);
            if path_application != application {
                return Some(PreparedCodeOperation::Reply(code_reply(
                    Ok(code_error("bad_name")),
                    1,
                )));
            }
            if !path.is_valid_path_entry(&replacement) {
                return Some(PreparedCodeOperation::Reply(code_reply(
                    Ok(code_error("bad_directory")),
                    1,
                )));
            }
            Some(PreparedCodeOperation::ReplacePath {
                application,
                path: replacement,
                reductions: 1,
            })
        }
        CodeServiceOperation::DelPath(target) => Some(PreparedCodeOperation::DelPath {
            target,
            reductions: 1,
        }),
        CodeServiceOperation::SetPath(paths) => {
            let mut reductions = 0u32;
            if !paths.iter().all(|candidate| {
                reductions = reductions.saturating_add(1);
                path.is_valid_path_entry(candidate)
            }) {
                return Some(PreparedCodeOperation::Reply(code_reply(
                    Ok(code_error("bad_directory")),
                    reductions,
                )));
            }
            Some(PreparedCodeOperation::SetPath { paths, reductions })
        }
        CodeServiceOperation::Delete { module, raw } => Some(PreparedCodeOperation::Delete {
            module,
            raw,
            reductions: 1,
        }),
        CodeServiceOperation::IsLoaded(module) => {
            let server = code_server_lock!(code_server, observation, observation_kind);
            let result = if server.is_loaded(&module) {
                let filename = server
                    .source_path(&module)
                    .cloned()
                    .unwrap_or_else(|| LoadedFilename::Atom("preloaded".to_owned()));
                let filename = match filename {
                    LoadedFilename::Path(path) => CodeFilename::Charlist(
                        path.to_string_lossy().chars().map(u32::from).collect(),
                    ),
                    LoadedFilename::IntegerList(items) => CodeFilename::IntegerList(items),
                    LoadedFilename::Term(value) => CodeFilename::Owned(value),
                    LoadedFilename::Atom(name) => CodeFilename::Atom(code_atom(&name)),
                };
                CodeServiceValue::LoadedFile(filename)
            } else {
                atom("false")
            };
            Some(PreparedCodeOperation::Reply(code_reply(Ok(result), 1)))
        }
        CodeServiceOperation::Which(module) => {
            let loaded = {
                let server = code_server_lock!(code_server, observation, observation_kind);
                server.is_loaded(&module).then(|| {
                    server
                        .source_path(&module)
                        .cloned()
                        .unwrap_or_else(|| LoadedFilename::Atom("preloaded".to_owned()))
                })
            };
            let result = match loaded {
                Some(LoadedFilename::Path(path)) => charlist(&path.to_string_lossy()),
                Some(LoadedFilename::IntegerList(items)) => integer_list(items),
                Some(LoadedFilename::Term(value)) => CodeServiceValue::Owned(value),
                Some(LoadedFilename::Atom(name)) => {
                    atom_value(Atom::from_utf8(name.as_bytes()).expect("stored atom filename"))
                }
                None => path
                    .which(&module)
                    .map(|path| charlist(&path.to_string_lossy()))
                    .unwrap_or_else(|| atom("non_existing")),
            };
            Some(PreparedCodeOperation::Reply(code_reply(Ok(result), 1)))
        }
        CodeServiceOperation::GetObjectCode(module) => {
            // OTP code_server:get_object_code rejects non-basename module
            // names, then reads the path source without loading or lowering it.
            let name = module.as_str();
            let basename = !name.contains('/');
            #[cfg(windows)]
            let basename = basename && !name.contains('\\') && name.chars().nth(1) != Some(':');
            let resolved = basename
                .then(|| path.resolve_module(&module).ok().flatten())
                .flatten();
            let result = resolved
                .and_then(|resolved| {
                    let filename = if resolved.filename.is_absolute() {
                        resolved.filename
                    } else {
                        std::env::current_dir().ok()?.join(resolved.filename)
                    };
                    Some(CodeServiceValue::ObjectCode {
                        module,
                        bytes: resolved.bytes,
                        filename: filename.to_string_lossy().chars().map(u32::from).collect(),
                    })
                })
                .unwrap_or_else(|| atom("error"));
            Some(PreparedCodeOperation::Reply(code_reply(Ok(result), 1)))
        }
        CodeServiceOperation::WhereIsFile(filename) => {
            let result = path
                .where_is_file(&filename)
                .map(|path| charlist(&path.to_string_lossy()))
                .unwrap_or_else(|| atom("non_existing"));
            Some(PreparedCodeOperation::Reply(code_reply(Ok(result), 1)))
        }
        CodeServiceOperation::ReleaseInstallCheck { root, vsn } => {
            let mismatch = dreamvm_config::Releases::read(&root)
                .ok()
                .and_then(|entries| entries.into_iter().find(|entry| entry.vsn == vsn))
                .is_some_and(|target| target.erts_vsn != dreamvm_interp::pinned_erts_version());
            let result = release_install_check_value(mismatch, &vsn);
            Some(PreparedCodeOperation::Reply(code_reply(Ok(result), 1)))
        }
        _ => None,
    }
}

// Preparation runs outside the code lane's registry lock. Keep output order
// independent of worker completion order, including all reported failures.
fn parallel_map_indexed<T: Send, R: Send>(
    items: Vec<T>,
    f: impl Fn(usize, T) -> R + Sync,
) -> Vec<R> {
    if items.len() < 2 {
        return items
            .into_iter()
            .enumerate()
            .map(|(index, item)| f(index, item))
            .collect();
    }
    let workers = items.len().min(
        std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .min(8),
    );
    let allocation_context = dreamvm_alloc::capture_context();
    let results = Mutex::new((0..items.len()).map(|_| None).collect::<Vec<_>>());
    let queue = Mutex::new(items.into_iter().enumerate());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let f = &f;
            let queue = &queue;
            let results = &results;
            let allocation_context = &allocation_context;
            scope.spawn(move || {
                dreamvm_alloc::use_thread_caches();
                let _allocation_scope = allocation_context.as_ref().map(|context| context.enter());
                loop {
                    let next = queue
                        .lock()
                        .expect("preparation queue is not poisoned")
                        .next();
                    let Some((index, item)) = next else { break };
                    let result = f(index, item);
                    results
                        .lock()
                        .expect("preparation results are not poisoned")[index] = Some(result);
                }
            });
        }
    });
    results
        .into_inner()
        .expect("preparation results are not poisoned")
        .into_iter()
        .map(|result| result.expect("every preparation worker joined"))
        .collect()
}

// Observation and operation kind name the existing lock measurements without
// changing the independently owned production preparation inputs.
#[cfg_attr(feature = "test-observability", allow(clippy::too_many_arguments))]
fn prepare_operation(
    operation: CodeServiceOperation,
    native_imports: Arc<dreamvm_nif::imports::NativeImportState>,
    code_server: Arc<Mutex<CodeServer>>,
    path: CodePath,
    prepared_cache: Arc<PreparedModuleCache>,
    atom_table: Arc<dreamvm_atom_table::AtomTable>,
    bif_table: Arc<dreamvm_bif_erlang::BifTable>,
    #[cfg(feature = "test-observability")] observation: &CodeServiceObservation,
    #[cfg(feature = "test-observability")]
    observation_kind: dreamvm_interp::code_service_observation::CodeServiceOperationKind,
) -> Result<PreparedCodeOperation, String> {
    if is_concurrent_query(&operation)
        || matches!(
            operation,
            CodeServiceOperation::AllAvailable
                | CodeServiceOperation::ModuleStatus(_)
                | CodeServiceOperation::ModifiedModules
                | CodeServiceOperation::StickDir { .. }
                | CodeServiceOperation::StickModule { .. }
                | CodeServiceOperation::AddPath { .. }
                | CodeServiceOperation::AddPaths { .. }
                | CodeServiceOperation::ReplacePath { .. }
                | CodeServiceOperation::DelPath(_)
                | CodeServiceOperation::SetPath(_)
                | CodeServiceOperation::Delete { .. }
                | CodeServiceOperation::IsLoaded(_)
                | CodeServiceOperation::Which(_)
                | CodeServiceOperation::GetObjectCode(_)
                | CodeServiceOperation::WhereIsFile(_)
                | CodeServiceOperation::ReleaseInstallCheck { .. }
        )
    {
        return prepare_query(
            operation,
            &native_imports,
            &code_server,
            &path,
            #[cfg(feature = "test-observability")]
            observation,
            #[cfg(feature = "test-observability")]
            observation_kind,
        )
        .ok_or_else(|| "unrecognized code query".to_string());
    }

    let mut reductions = 0u32;
    match operation {
        CodeServiceOperation::EnsureLoaded(module)
        | CodeServiceOperation::BootEnsureLoaded { module, .. } => {
            reductions = reductions.saturating_add(1);
            if code_server_lock!(code_server, observation, observation_kind).is_loaded(&module) {
                return Ok(PreparedCodeOperation::Reply(code_reply(
                    Ok(module_success(module)),
                    reductions,
                )));
            }
            prepared_cache.maybe_prewarm_for_trigger(&path, &module, &bif_table);
            match resolved_candidate_with_slot(
                module.clone(),
                &path,
                &bif_table,
                prepared_cache.lookup_slot(&path, &module),
            ) {
                Ok(candidate) => Ok(PreparedCodeOperation::Single {
                    kind: SingleLoadKind::Ensure,
                    candidate,
                    reductions,
                }),
                Err(reason) => Ok(PreparedCodeOperation::Reply(code_reply(
                    Ok(code_error(reason)),
                    reductions,
                ))),
            }
        }
        CodeServiceOperation::LoadFile(module) => {
            reductions = reductions.saturating_add(1);
            match resolved_candidate(module, &path, &atom_table, &bif_table) {
                Ok(candidate) => Ok(PreparedCodeOperation::Single {
                    kind: SingleLoadKind::Load,
                    candidate,
                    reductions,
                }),
                Err(reason) => Ok(PreparedCodeOperation::Reply(code_reply(
                    Ok(code_error(reason)),
                    reductions,
                ))),
            }
        }
        CodeServiceOperation::LoadAbs { module, path } => {
            reductions = reductions.saturating_add(1);
            // OTP code_server resolves load_abs through filename:absname.
            // Keep cwd access in the existing off-thread preparation owner.
            let absolute = if path.is_absolute() {
                Ok(path)
            } else {
                std::env::current_dir().map(|cwd| cwd.join(path))
            };
            let prepared = absolute.map_err(|_| "nofile").and_then(|path| {
                let path = path.components().collect::<std::path::PathBuf>();
                let bytes = std::fs::read(&path).map_err(|_| "nofile")?;
                prepare_candidate(
                    module,
                    LoadedFilename::Path(path),
                    &bytes,
                    &atom_table,
                    &bif_table,
                )
            });
            match prepared {
                Ok(candidate) => Ok(PreparedCodeOperation::Single {
                    kind: SingleLoadKind::Load,
                    candidate,
                    reductions,
                }),
                Err(reason) => Ok(PreparedCodeOperation::Reply(code_reply(
                    Ok(code_error(reason)),
                    reductions,
                ))),
            }
        }
        CodeServiceOperation::LoadBinary {
            module,
            filename,
            binary,
        } => {
            reductions = reductions.saturating_add(1);

            let bytes = binary.as_slice();
            match prepare_candidate(module, filename, bytes, &atom_table, &bif_table) {
                Ok(candidate) => Ok(PreparedCodeOperation::Single {
                    kind: SingleLoadKind::LoadBinaryAutoPurge,
                    candidate,
                    reductions,
                }),
                Err(reason) => Ok(PreparedCodeOperation::Reply(code_reply(
                    Ok(code_error(reason)),
                    reductions,
                ))),
            }
        }
        CodeServiceOperation::BootEnsureModulesLoaded { modules, .. } => {
            prepared_cache.maybe_prewarm_for_boot_path(&path, &bif_table);
            let mut seen = HashSet::new();
            let unloaded = {
                let server = code_server_lock!(code_server, observation, observation_kind);
                modules
                    .iter()
                    .filter(|module| seen.insert((*module).clone()) && !server.is_loaded(module))
                    .cloned()
                    .collect()
            };
            let mut prepared: HashMap<_, _> = parallel_map_indexed(unloaded, |_, module| {
                let result = resolved_candidate_with_slot(
                    module.clone(),
                    &path,
                    &bif_table,
                    prepared_cache.lookup_slot(&path, &module),
                );
                (module, result)
            })
            .into_iter()
            .collect();
            let remaining = modules
                .into_iter()
                .map(|module| {
                    let result = prepared
                        .remove(&module)
                        .map_or(Ok(None), |result| result.map(Some));
                    (module, result)
                })
                .collect();
            Ok(PreparedCodeOperation::BootMany(BootLoadState {
                remaining,
                ready: Vec::new(),
                positions: Vec::new(),
                reductions: 0,
            }))
        }
        CodeServiceOperation::EnsureModulesLoaded(modules) => {
            let mut candidates = Vec::new();
            let mut errors = Vec::new();
            let mut modules = modules;
            modules.sort_by(|left, right| left.as_str().cmp(right.as_str()));
            modules.dedup();
            reductions = modules.len() as u32;
            modules.retain(|module| {
                !code_server_lock!(code_server, observation, observation_kind).is_loaded(module)
            });
            let prepared = parallel_map_indexed(modules, |_, module| {
                let result = resolved_candidate_with_slot(
                    module.clone(),
                    &path,
                    &bif_table,
                    prepared_cache.lookup_slot(&path, &module),
                );
                (module, result)
            });
            for (module, result) in prepared {
                match result {
                    Ok(candidate) => candidates.push(candidate),
                    Err(reason) => errors.push((module, reason)),
                }
            }
            Ok(PreparedCodeOperation::EnsureMany {
                candidates,
                errors,
                reductions,
            })
        }
        CodeServiceOperation::AtomicLoad(inputs) => {
            prepare_atomic_inputs(inputs, &path, &atom_table, &bif_table)
        }

        CodeServiceOperation::FinishLoading { registry, handles } => Ok(
            prepare_finish_loading_handles(registry, handles, &atom_table, &bif_table),
        ),
        CodeServiceOperation::FinishAfterOnLoad(module) => {
            Ok(PreparedCodeOperation::FinishAfterOnLoad { module })
        }
        _ => Err("unrecognized code operation".to_string()),
    }
}

fn prepare_atomic_inputs(
    mut inputs: Vec<AtomicLoadInput>,
    path: &CodePath,
    atom_table: &dreamvm_atom_table::AtomTable,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<PreparedCodeOperation, String> {
    let mut names = inputs
        .iter()
        .map(|input| match input {
            AtomicLoadInput::Module(module) => module,
            AtomicLoadInput::Binary { module, .. } => module,
        })
        .collect::<Vec<_>>();
    names.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    let mut duplicates = Vec::new();
    for pair in names.windows(2).rev() {
        if pair[0] == pair[1] {
            duplicates.push((pair[0].clone(), "duplicated"));
        }
    }
    let mut reductions = 0u32;
    if !duplicates.is_empty() {
        return Ok(PreparedCodeOperation::Reply(code_reply(
            Ok(error_list(duplicates)),
            reductions,
        )));
    }

    // OTP code:prepare_loading_2/2 combines load_bins errors and candidates
    // before load_mods results. Preserve authored order within each group;
    // interleaved module names must not precede binary preparation failures.
    inputs.sort_by_key(|input| matches!(input, AtomicLoadInput::Module(_)));
    let mut candidates = Vec::new();
    let mut errors = Vec::new();
    reductions = inputs.len() as u32;
    let prepared = parallel_map_indexed(inputs, |_, input| {
        let (module, prepared) = match input {
            AtomicLoadInput::Module(module) => {
                let prepared = resolved_candidate(module.clone(), path, atom_table, bif_table);
                (module, prepared)
            }
            AtomicLoadInput::Binary {
                module,
                filename,
                bytes,
            } => {
                let prepared =
                    prepare_candidate(module.clone(), filename, &bytes, atom_table, bif_table);
                (module, prepared)
            }
        };
        (module, prepared)
    });
    for (module, prepared) in prepared {
        match prepared {
            Ok(candidate) => candidates.push(candidate),
            Err(reason) => errors.push((module, reason)),
        }
    }
    if !errors.is_empty() {
        return Ok(PreparedCodeOperation::Reply(code_reply(
            Ok(error_list(errors)),
            reductions,
        )));
    }
    let on_load = candidates
        .iter()
        .filter(|candidate| candidate.info.on_load.is_some())
        .map(|candidate| (candidate.module.clone(), "on_load_not_allowed"))
        .collect::<Vec<_>>();
    if !on_load.is_empty() {
        return Ok(PreparedCodeOperation::Reply(code_reply(
            Ok(error_list(on_load)),
            reductions,
        )));
    }
    Ok(PreparedCodeOperation::Atomic {
        candidates,
        reductions,
    })
}

// This worker runs only after the VM's existing loading lane is acquired.
// Waiting requests retain capabilities, so a preceding rejection restores the
// same handles before the next operation validates them.

fn prepare_finish_loading_handles(
    registry: Arc<dreamvm_bif_erlang::prepared_code::PreparedCodeRegistry>,
    handles: Vec<dreamvm_term::MagicPayload>,
    atom_table: &dreamvm_atom_table::AtomTable,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> PreparedCodeOperation {
    use dreamvm_bif_erlang::prepared_code::PreparedCodeClaimRejection;
    let mut candidates = Vec::new();
    let mut errors = Vec::new();
    if candidates.try_reserve_exact(handles.len()).is_err()
        || errors.try_reserve_exact(handles.len()).is_err()
    {
        return PreparedCodeOperation::Reply(code_reply(
            Err(system_limit_code_service_failure()),
            0,
        ));
    }
    let claim = match registry.claim_selected_many(handles) {
        Ok(claim) => claim,
        Err(error) => {
            return PreparedCodeOperation::Reply(code_reply(
                Err(match error {
                    PreparedCodeClaimRejection::InvalidHandle => badarg_code_service_failure(),
                    PreparedCodeClaimRejection::Allocation => system_limit_code_service_failure(),
                }),
                0,
            ));
        }
    };
    let reductions = claim.prepared().len() as u32;
    let prepared = parallel_map_indexed(
        claim.prepared().collect(),
        |_, (module, bytes, instrumented, coverage_mode)| {
            let result = prepare_candidate(
                module.clone(),
                LoadedFilename::Atom("preloaded".to_owned()),
                bytes,
                atom_table,
                bif_table,
            )
            .map(|mut candidate| {
                candidate.line_breakpoint_instrumented = Some(*instrumented);
                candidate.coverage_mode = Some(*coverage_mode);
                candidate
            });
            (module.clone(), result)
        },
    );
    for (module, result) in prepared {
        match result {
            Ok(candidate) => candidates.push(candidate),
            Err(reason) => errors.push((module, reason)),
        }
    }
    if !errors.is_empty() {
        drop(claim);
        return PreparedCodeOperation::Reply(code_reply(Ok(error_list(errors)), reductions));
    }
    PreparedCodeOperation::Finish {
        candidates,
        claim,
        reductions,
    }
}

pub(crate) struct CodeOperationState {
    active: Option<ActiveOperation>,
    on_load: Vec<ActiveOperation>,
}

impl CodeOperationState {
    pub(crate) fn new() -> Self {
        Self {
            active: None,
            on_load: Vec::new(),
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    fn operation(&self, id: OperationId) -> Option<&ActiveOperation> {
        self.active
            .iter()
            .chain(self.on_load.iter())
            .find(|operation| operation.id == id)
    }

    fn operation_mut(&mut self, id: OperationId) -> Option<&mut ActiveOperation> {
        self.active
            .iter_mut()
            .chain(self.on_load.iter_mut())
            .find(|operation| operation.id == id)
    }
}

impl Default for CodeOperationState {
    fn default() -> Self {
        Self::new()
    }
}

impl Scheduler {
    fn prepare_on_load_hook(candidate: &PreparedCandidate) -> Option<PreparedOnLoadHook> {
        let on_load = candidate.info.on_load.as_ref()?;
        debug_assert_eq!(on_load.module, candidate.module);
        debug_assert_eq!(on_load.arity, 0);
        let function = candidate
            .candidate
            .atom_image
            .locus_of(&on_load.function)
            .expect("lowered on-load function belongs to the portable atom image");
        let entry_ip = candidate
            .candidate
            .resolve_function(&on_load.function, 0)
            .expect("loader-proved on-load function has an executable entry");
        Some(PreparedOnLoadHook { function, entry_ip })
    }

    // finish_loading clears the previous generation's breakpoints before
    // entering an on-load hook, including when that hook later refuses.
    // Empty callable snapshots retire the original surfaces without applying
    // deferred on_load patterns, which belong to successful publication.
    fn prepare_on_load_trace_admission<'a>(
        vm: &'a dreamvm_bif_erlang::VmRegistries,
        metadata: &[(Atom, Option<PreparedOnLoadHook>)],
    ) -> Result<
        Option<dreamvm_bif_erlang::trace::PreparedSelectedModuleTracePublication<'a>>,
        std::collections::TryReserveError,
    > {
        if !metadata.iter().any(|(_, hook)| hook.is_some()) {
            return Ok(None);
        }
        let mut modules = Vec::new();
        modules.try_reserve_exact(metadata.len())?;
        for (module, hook) in metadata {
            if hook.is_some() {
                modules.push((module.clone(), Vec::new(), Vec::new()));
            }
        }
        dreamvm_bif_erlang::trace::prepare_selected_module_trace_publication(vm, &modules).map(Some)
    }

    fn retire_on_load_trace_admission(
        retirement: Option<dreamvm_bif_erlang::trace::SelectedModuleTraceRetirement>,
    ) {
        if let Some(retirement) = retirement {
            retirement
                .retire()
                .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        }
    }

    fn activate_on_load_hook(
        activated: &ActivatedExecutionModule,
        hook: PreparedOnLoadHook,
    ) -> ActivatedOnLoadHook {
        let function = activated
            .atom(hook.function)
            .expect("activated on-load function retains its exact atom locus")
            .clone();
        ActivatedOnLoadHook {
            function,
            entry_ip: hook.entry_ip,
        }
    }

    #[cfg(feature = "test-observability")]
    fn active_code_service_observation_kind(
        &self,
    ) -> dreamvm_interp::code_service_observation::CodeServiceOperationKind {
        self.code_operations
            .active
            .as_ref()
            .map(|active| active.observation.kind())
            .unwrap_or(
                dreamvm_interp::code_service_observation::CodeServiceOperationKind::EnsureLoaded,
            )
    }

    fn check_code_candidate(
        &self,
        module: &DreamModule,
    ) -> Result<
        Vec<&'static dreamvm_nif::imports::BeamImportRegistration>,
        dreamvm_nif::imports::StrictImportViolation,
    > {
        self.env.native_imports.check_module_reload(
            module.module_name().as_str(),
            |_, function, arity| {
                if module
                    .metadata
                    .exports
                    .iter()
                    .any(|(export, export_arity)| {
                        module
                            .atom(*export)
                            .expect("an export belongs to its module atom image")
                            .as_str()
                            == function
                            && *export_arity == arity
                    })
                {
                    dreamvm_nif::imports::ImportTargetStatus::Ok
                } else {
                    dreamvm_nif::imports::ImportTargetStatus::MissingExport
                }
            },
        )
    }

    /// Reserve, activate, and stage one prepared module without retaining a
    /// portable owner in CodeServer state or holding its lock across term
    /// activation.
    #[cfg(not(target_pointer_width = "64"))]
    fn activate_code_candidate(
        &mut self,
        candidate: &PreparedCandidate,
    ) -> ModuleActivationAttempt<StagedCodeCandidate> {
        self.env
            .vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Code)
            .with_scope(|| {
                let module = candidate.module.clone();
                let on_load = Self::prepare_on_load_hook(candidate);
                let mut server = code_server_lock!(
                    self.env.code_server,
                    self.env.code_service_observation,
                    self.active_code_service_observation_kind()
                );
                let trace = match Self::prepare_on_load_trace_admission(
                    &self.env.vm_registries,
                    &[(module.clone(), on_load)],
                ) {
                    Ok(trace) => trace,
                    Err(_) => {
                        return ModuleActivationAttempt::Rejected(vec![
                            StageModuleError::ActivationStorage,
                        ]);
                    }
                };
                let token = match server.stage_module(
                    Arc::clone(&candidate.candidate),
                    candidate.info.clone(),
                    Some(candidate.source.clone()),
                ) {
                    Ok(token) => token,
                    Err(StageModuleError::ActivationReserved { module }) => {
                        let retry = server.module_activation_retry(&module);
                        drop(server);
                        return retry.map_or_else(
                            || {
                                ModuleActivationAttempt::Rejected(vec![
                                    StageModuleError::ActivationReserved { module },
                                ])
                            },
                            |retry| {
                                ModuleActivationAttempt::Retry(module_activation_retry_future(
                                    retry,
                                ))
                            },
                        );
                    }
                    Err(error) => return ModuleActivationAttempt::Rejected(vec![error]),
                };
                let activated = server
                    .acquire_pending_for_on_load(&token)
                    .expect("the exact default stage token retains its activated pending owner");
                let instrumented = candidate
                    .line_breakpoint_instrumented
                    .unwrap_or_else(|| self.env.vm_registries.debugger_line_breakpoints_enabled());
                activated.set_line_breakpoint_instrumented(instrumented);
                let coverage_mode = candidate
                    .coverage_mode
                    .unwrap_or_else(|| self.env.vm_registries.coverage_mode());
                activated.configure_coverage_mode(coverage_mode);
                let on_load = on_load.map(|hook| Self::activate_on_load_hook(&activated, hook));
                let retirement = trace.map(|trace| trace.commit(|| {}));
                drop(server);
                Self::retire_on_load_trace_admission(retirement);
                ModuleActivationAttempt::Staged(StagedCodeCandidate {
                    module,
                    token,
                    activated,
                    on_load,
                })
            })
    }

    #[cfg(target_pointer_width = "64")]
    fn activate_code_candidate(
        &mut self,
        candidate: &PreparedCandidate,
    ) -> ModuleActivationAttempt<StagedCodeCandidate> {
        self.env.vm_registries.memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Code)
            .with_scope(|| {
            let module = candidate.module.clone();
            let on_load = Self::prepare_on_load_hook(candidate);
            let mut claim = {
                let mut server = code_server_lock!(
                    self.env.code_server,
                    self.env.code_service_observation,
                    self.active_code_service_observation_kind()
                );
                match server.reserve_module_activation(
                    Arc::clone(&candidate.candidate),
                    candidate.info.clone(),
                    Some(candidate.source.clone()),
                ) {
                    Ok(claim) => claim,
                    Err(StageModuleError::ActivationReserved { module }) => {
                        let retry = server.module_activation_retry(&module).expect(
                            "an activation reservation rejection retains its retry control",
                        );
                        drop(server);
                        return ModuleActivationAttempt::Retry(module_activation_retry_future(
                            retry,
                        ));
                    }
                    Err(error) => {
                        drop(server);
                        return ModuleActivationAttempt::Rejected(vec![error]);
                    }
                }
            };

            // Single activation keeps the original scheduler lease and avoids
            // a worker round trip for tiny modules. Synchronous Fragment proof
            // now drains reserved initialization and scalar extents in bulk.
            if let Err(error) = claim.prepare_activation(self.kernel.state().term_domain_lease()) {
                let abort = {
                    let mut server = code_server_lock!(
                        self.env.code_server,
                        self.env.code_service_observation,
                        self.active_code_service_observation_kind()
                    );
                    server.abort_module_activation(&mut claim)
                };
                drop(claim);
                if let Err(abort_error) = abort {
                    panic!(
                        "module activation failed ({error}) and its exact abort was rejected: {abort_error}"
                    );
                }
                return ModuleActivationAttempt::Failed(module_activation_failure_result(&error));
            }

            let prepared = claim
                .into_prepared()
                .expect("a successfully activated claim is allocation-complete");
            let staged = {
                let mut server = code_server_lock!(
                    self.env.code_server,
                    self.env.code_service_observation,
                    self.active_code_service_observation_kind()
                );
                let trace = match Self::prepare_on_load_trace_admission(
                    &self.env.vm_registries,
                    &[(module.clone(), on_load)],
                ) {
                    Ok(trace) => trace,
                    Err(_) => {
                        drop(server);
                        drop(prepared);
                        return ModuleActivationAttempt::Rejected(vec![StageModuleError::ActivationStorage]);
                    }
                };
                match server.stage_activated(prepared) {
                    Ok(token) => {
                        let activated = server
                            .acquire_pending_for_on_load(&token)
                            .expect("the exact staged token retains its activated pending owner");
                        let instrumented = candidate
                            .line_breakpoint_instrumented
                            .unwrap_or_else(|| {
                                self.env.vm_registries.debugger_line_breakpoints_enabled()
                            });
                        activated.set_line_breakpoint_instrumented(instrumented);
                        let coverage_mode = candidate
                            .coverage_mode
                            .unwrap_or_else(|| self.env.vm_registries.coverage_mode());
                        activated.configure_coverage_mode(coverage_mode);
                        let on_load =
                            on_load.map(|hook| Self::activate_on_load_hook(&activated, hook));
                        let retirement = trace.map(|trace| trace.commit(|| {}));
                        drop(server);
                        Self::retire_on_load_trace_admission(retirement);
                        Ok(StagedCodeCandidate {
                            module,
                            token,
                            activated,
                            on_load,
                        })
                    }
                    Err(rejection) => Err(rejection),
                }
            };
            match staged {
                Ok(staged) => ModuleActivationAttempt::Staged(staged),
                Err(rejection) => {
                    let error = rejection.error().to_string();
                    drop(rejection);
                    panic!("the exact prepared module activation must stage: {error}");
                }
            }
        })
    }

    pub(super) fn activate_autoload_candidate(
        &mut self,
        candidate: Arc<DreamModule>,
        info: LoadedModuleInfo,
        source: Option<LoadedFilename>,
    ) -> AutoloadActivationAttempt {
        if let Err(error) = self.check_code_candidate(&candidate) {
            return AutoloadActivationAttempt::Rejected(error.to_string());
        }
        let prepared = PreparedCandidate {
            module: candidate.module_name().clone(),
            candidate,
            info,
            source: source.unwrap_or_else(|| LoadedFilename::Atom("preloaded".to_owned())),
            line_breakpoint_instrumented: None,
            coverage_mode: None,
        };
        match self.activate_code_candidate(&prepared) {
            ModuleActivationAttempt::Staged(staged) => {
                AutoloadActivationAttempt::Staged(AutoloadStagedCandidate {
                    module: staged.module,
                    token: staged.token,
                    activated: staged.activated,
                    has_on_load: staged.on_load.is_some(),
                })
            }
            ModuleActivationAttempt::Retry(retry) => AutoloadActivationAttempt::Retry(retry),
            ModuleActivationAttempt::Rejected(errors) => AutoloadActivationAttempt::Rejected(
                errors
                    .first()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "module activation rejected".to_owned()),
            ),
            #[cfg(target_pointer_width = "64")]
            ModuleActivationAttempt::Failed(outcome) => {
                AutoloadActivationAttempt::Rejected(match outcome {
                    Ok(term) => format!("module activation failed: {term:?}"),
                    Err(error) => format!("module activation failed: {error:?}"),
                })
            }
        }
    }

    /// Reserve, activate, and stage one complete prepared batch. The incoming
    /// portable work result remains outside CodeServer and is retained only so
    /// an activation-reservation collision can retry the same operation.
    #[cfg(not(target_pointer_width = "64"))]
    fn activate_code_candidate_batch(
        &mut self,
        candidates: &[PreparedCandidate],
    ) -> ModuleActivationAttempt<Vec<StagedCodeCandidate>> {
        self.env
            .vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Code)
            .with_scope(|| {
                let metadata = candidates
                    .iter()
                    .map(|candidate| {
                        (
                            candidate.module.clone(),
                            Self::prepare_on_load_hook(candidate),
                        )
                    })
                    .collect::<Vec<_>>();
                let activation_inputs = candidates
                    .iter()
                    .map(|candidate| {
                        (
                            Arc::clone(&candidate.candidate),
                            candidate.info.clone(),
                            Some(candidate.source.clone()),
                        )
                    })
                    .collect();
                let mut server = code_server_lock!(
                    self.env.code_server,
                    self.env.code_service_observation,
                    self.active_code_service_observation_kind()
                );
                let trace =
                    match Self::prepare_on_load_trace_admission(&self.env.vm_registries, &metadata)
                    {
                        Ok(trace) => trace,
                        Err(_) => {
                            return ModuleActivationAttempt::Rejected(vec![
                                StageModuleError::ActivationStorage,
                            ]);
                        }
                    };
                let tokens = match server.stage_modules_atomically(activation_inputs) {
                    Ok(tokens) => tokens,
                    Err(StageModuleError::ActivationReserved { module }) => {
                        let retry = server.module_activation_retry(&module);
                        drop(server);
                        return retry.map_or_else(
                            || {
                                ModuleActivationAttempt::Rejected(vec![
                                    StageModuleError::ActivationReserved { module },
                                ])
                            },
                            |retry| {
                                ModuleActivationAttempt::Retry(module_activation_retry_future(
                                    retry,
                                ))
                            },
                        );
                    }
                    Err(error) => return ModuleActivationAttempt::Rejected(vec![error]),
                };
                let staged = tokens
                    .into_iter()
                    .zip(metadata)
                    .zip(candidates)
                    .map(|((token, (module, on_load)), candidate)| {
                        let activated = server
                            .acquire_pending_for_on_load(&token)
                            .expect("each default batch token retains its activated pending owner");
                        let instrumented =
                            candidate.line_breakpoint_instrumented.unwrap_or_else(|| {
                                self.env.vm_registries.debugger_line_breakpoints_enabled()
                            });
                        activated.set_line_breakpoint_instrumented(instrumented);
                        let coverage_mode = candidate
                            .coverage_mode
                            .unwrap_or_else(|| self.env.vm_registries.coverage_mode());
                        activated.configure_coverage_mode(coverage_mode);
                        let on_load =
                            on_load.map(|hook| Self::activate_on_load_hook(&activated, hook));
                        StagedCodeCandidate {
                            module,
                            token,
                            activated,
                            on_load,
                        }
                    })
                    .collect();
                let retirement = trace.map(|trace| trace.commit(|| {}));
                drop(server);
                Self::retire_on_load_trace_admission(retirement);
                ModuleActivationAttempt::Staged(staged)
            })
    }

    #[cfg(target_pointer_width = "64")]
    fn activate_code_candidate_batch(
        &mut self,
        candidates: &[PreparedCandidate],
    ) -> ModuleActivationAttempt<Vec<StagedCodeCandidate>> {
        self.env.vm_registries.memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Code)
            .with_scope(|| {
            let metadata = candidates
                .iter()
                .map(|candidate| {
                    (
                        candidate.module.clone(),
                        Self::prepare_on_load_hook(candidate),
                    )
                })
                .collect::<Vec<_>>();
            let mut staged = Vec::with_capacity(candidates.len());
            let activation_inputs = candidates
                .iter()
                .map(|candidate| {
                    (
                        Arc::clone(&candidate.candidate),
                        candidate.info.clone(),
                        Some(candidate.source.clone()),
                    )
                })
                .collect();
            let claim = {
                let mut server = code_server_lock!(
                    self.env.code_server,
                    self.env.code_service_observation,
                    self.active_code_service_observation_kind()
                );
                match server.reserve_module_activation_batch(activation_inputs) {
                    Ok(claim) => claim,
                    Err(rejection) => {
                        let retry = match rejection.failure() {
                            ModuleActivationBatchReservationFailure::Rejected(errors) => {
                                errors.iter().find_map(|error| match error {
                                    StageModuleError::ActivationReserved { module } => {
                                        server.module_activation_retry(module)
                                    }
                                    _ => None,
                                })
                            }
                            ModuleActivationBatchReservationFailure::CodeServerClosed
                            | ModuleActivationBatchReservationFailure::ActivationStorage => None,
                        };
                        if let Some(retry) = retry {
                            drop(server);
                            drop(rejection);
                            return ModuleActivationAttempt::Retry(
                                module_activation_retry_future(retry),
                            );
                        }
                        let errors = match rejection.failure() {
                            ModuleActivationBatchReservationFailure::CodeServerClosed => {
                                vec![StageModuleError::CodeServerClosed]
                            }
                            ModuleActivationBatchReservationFailure::ActivationStorage => {
                                vec![StageModuleError::ActivationStorage]
                            }
                            ModuleActivationBatchReservationFailure::Rejected(errors) => {
                                errors.clone()
                            }
                        };
                        drop(server);
                        drop(rejection);
                        return ModuleActivationAttempt::Rejected(errors);
                    }
                }
            };

            let activated = match claim.prepare_all(self.kernel.state().term_domain_lease()) {
                Ok(activated) => activated,
                Err(rejection) => {
                    let failure = match rejection.failure() {
                        ModuleActivationBatchPreparationFailure::Activation(error) => match error {
                            ModuleActivationFailure::Allocation
                            | ModuleActivationFailure::AtomResolution(_)
                            | ModuleActivationFailure::Literal(_) => {
                                Ok(Err(system_limit_code_service_failure()))
                            }
                            ModuleActivationFailure::TerminalReservation { .. }
                            | ModuleActivationFailure::ForeignVmLease
                            | ModuleActivationFailure::AtomIdentity => Err(error.to_string()),
                        },
                        ModuleActivationBatchPreparationFailure::IncompleteClaim => {
                            Err(rejection.failure().to_string())
                        }
                    };
                    let mut batch = rejection.into_batch();
                    let abort = {
                        let mut server = code_server_lock!(
                            self.env.code_server,
                            self.env.code_service_observation,
                            self.active_code_service_observation_kind()
                        );
                        server.abort_module_activation_batch(&mut batch)
                    };
                    drop(batch);
                    if let Err(abort_error) = abort {
                        panic!(
                            "module batch activation failure could not abort exactly: {abort_error}"
                        );
                    }
                    match failure {
                        Ok(outcome) => return ModuleActivationAttempt::Failed(outcome),
                        Err(error) => panic!(
                            "reserved module batch activation violated its VM invariant: {error}"
                        ),
                    }
                }
            };
            let prepared = activated.into_prepared();
            let stage = {
                let mut server = code_server_lock!(
                    self.env.code_server,
                    self.env.code_service_observation,
                    self.active_code_service_observation_kind()
                );
                let trace = match Self::prepare_on_load_trace_admission(
                    &self.env.vm_registries, &metadata,
                ) {
                    Ok(trace) => trace,
                    Err(_) => {
                        drop(server);
                        drop(prepared);
                        return ModuleActivationAttempt::Rejected(vec![StageModuleError::ActivationStorage]);
                    }
                };
                match server.stage_activated_batch(prepared) {
                    Ok(tokens) => {
                        debug_assert_eq!(tokens.len(), metadata.len());
                        for ((token, (module, on_load)), candidate) in
                            tokens.into_iter().zip(metadata).zip(candidates)
                        {
                            let activated = server.acquire_pending_for_on_load(&token).expect(
                                "each exact batch token retains its activated pending owner",
                            );
                            let instrumented = candidate
                                .line_breakpoint_instrumented
                                .unwrap_or_else(|| {
                                    self.env.vm_registries.debugger_line_breakpoints_enabled()
                                });
                            activated.set_line_breakpoint_instrumented(instrumented);
                            let coverage_mode = candidate
                                .coverage_mode
                                .unwrap_or_else(|| self.env.vm_registries.coverage_mode());
                            activated.configure_coverage_mode(coverage_mode);
                            let on_load =
                                on_load.map(|hook| Self::activate_on_load_hook(&activated, hook));
                            staged.push(StagedCodeCandidate {
                                module,
                                token,
                                activated,
                                on_load,
                            });
                        }
                        let retirement = trace.map(|trace| trace.commit(|| {}));
                        drop(server);
                        Self::retire_on_load_trace_admission(retirement);
                        Ok(())
                    }
                    Err(rejection) => Err(rejection),
                }
            };
            match stage {
                Ok(()) => ModuleActivationAttempt::Staged(staged),
                Err(rejection) => {
                    let error = rejection.error().to_string();
                    drop(rejection);
                    panic!("the exact prepared module activation batch must stage: {error}");
                }
            }
        })
    }

    /// Commit exact staged owners into CodeServer and scheduler dispatch as one
    /// publication seam. ETF declarations and dispatch entries are installed
    /// together from the activated wrappers; no raw module owner crosses this
    /// boundary.
    fn commit_code_service_candidates(
        &self,
        permission: &dreamvm_code_server::CodePermission,
        candidates: Vec<StagedCodeCandidate>,
    ) -> Result<(), String> {
        let mut diagnostics = Vec::with_capacity(candidates.len());
        let mut validation_error = None;
        for candidate in &candidates {
            match self.check_code_candidate(candidate.activated.module()) {
                Ok(missing) => diagnostics.push((candidate.module.clone(), missing)),
                Err(error) => {
                    validation_error = Some(error.to_string());
                    break;
                }
            }
        }
        if let Some(error) = validation_error {
            let mut rejected_owners = Vec::with_capacity(candidates.len());
            let mut server = code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            );
            for candidate in candidates {
                let _ = server.abort_staged_module(candidate.token);
                rejected_owners.push(candidate.activated);
            }
            drop(server);
            drop(rejected_owners);
            return Err(error);
        }

        let mut tokens = Vec::with_capacity(candidates.len());
        let mut activated = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            tokens.push(candidate.token);
            activated.push(candidate.activated);
        }
        let mut server = code_server_lock!(
            self.env.code_server,
            self.env.code_service_observation,
            self.active_code_service_observation_kind()
        );
        let boot_notices = if let Some(active) = self
            .code_operations
            .active
            .as_ref()
            .filter(|active| active.boot_origin.is_some())
        {
            let positions = if let Some(position) = active.boot_position.as_ref() {
                std::slice::from_ref(position)
            } else {
                &active.boot_batch_positions
            };
            match server.prepare_boot_loaded_notifications(&tokens, positions) {
                Ok(notices) => notices,
                Err(error) => {
                    for token in tokens {
                        let _ = server.abort_staged_module(token);
                    }
                    return Err(format!("boot-loaded notice preparation: {error:?}"));
                }
            }
        } else {
            Vec::new()
        };
        let prepared_registration = match self
            .env
            .modules
            .prepare_registration_batch(&activated, true)
        {
            Ok(prepared) => prepared,
            Err(error) => {
                for token in tokens {
                    let _ = server.abort_staged_module(token);
                }
                drop(server);
                drop(activated);
                return Err(match error {
                    crate::module_registry::ModuleRegistrationBatchPreparationError::Foreign(
                        error,
                    ) => error.to_string(),
                    crate::module_registry::ModuleRegistrationBatchPreparationError::Storage => {
                        "module trace publication storage refused".into()
                    }
                });
            }
        };
        let link_publication = server.suspend_call_link_admission();
        let (_, generation_receipt) =
            match server.commit_staged_modules_for_publication(permission, &mut tokens) {
                Ok(committed) => committed,
                Err(error) => {
                    // Replay clones retire while the trace guard still pins the
                    // canonical deferred source. Original candidates retire only
                    // after the code guard has ended.
                    drop(prepared_registration);
                    drop(server);
                    drop(activated);
                    return Err(error.to_string());
                }
            };
        server
            .commit_boot_loaded_notifications(boot_notices)
            .expect("reserved boot-loaded notices join their exact module publication");
        for (module, missing) in diagnostics {
            self.env
                .native_imports
                .record_module_reload(module.as_str(), &missing);
        }
        server
            .finish_generation_publication(generation_receipt)
            .unwrap_or_else(|error| {
                panic!("committed code-service generation must seal under its lock: {error}")
            });
        // Seal and record the callable generation before displacing any
        // pattern source, so a failure above retains an empty retirement bag.
        let (_, trace_retirement) = prepared_registration.commit();
        drop(link_publication);
        drop(server);
        trace_retirement
            .retire()
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        Ok(())
    }

    pub(super) fn commit_autoload_staged_candidate(
        &self,
        permission: &dreamvm_code_server::CodePermission,
        candidate: AutoloadStagedCandidate,
    ) -> Result<(), String> {
        self.commit_code_service_candidates(
            permission,
            vec![StagedCodeCandidate {
                module: candidate.module,
                token: candidate.token,
                activated: candidate.activated,
                on_load: None,
            }],
        )
    }

    #[cold]
    #[inline(never)]
    pub(super) fn drive_code_operations(&mut self) {
        self.cancel_code_operation_if_needed();
        self.drain_code_operation_preparations();
        self.advance_awaiting_module_activation();
        self.advance_awaiting_load_binary_purge();
        self.advance_awaiting_on_load_coordinator();
        self.park_waiting_on_load_operation();
        self.queue_ready_on_load_operations();
        // Answer read-only queries before the lane gate below, so a load that
        // is running its `on_load` hook cannot starve them. See
        // `claim_concurrent_queries` for why that ordering is a deadlock.
        self.dispatch_concurrent_queries();
        if self.code_operations.is_active() {
            return;
        }
        let queued = {
            let mut queue = self
                .env
                .code_operations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let queued = queue.claim(self.id, &self.io.sched_inbox_notify);
            // Another scheduler can own the active operation. Keep the VM-wide
            // pending bit set in that case so the owner continues draining its
            // preparation channel and can finish the operation.
            if queued.is_none() && queue.is_idle() {
                self.env
                    .code_operation_pending
                    .store(false, std::sync::atomic::Ordering::Release);
            }
            queued
        };
        let queued = match queued {
            Some(ClaimedCodeOperation::New(queued)) => queued,
            Some(ClaimedCodeOperation::ResumeOnLoad(operation)) => {
                let index = self
                    .code_operations
                    .on_load
                    .iter()
                    .position(|retained| retained.id == operation)
                    .expect("a resumed claim retains its original operation");
                let retained = self.code_operations.on_load.remove(index);
                assert!(self.code_operations.active.replace(retained).is_none());
                let (module, phase) = match &mut self
                    .code_operations
                    .active
                    .as_mut()
                    .expect("resumed original operation")
                    .phase
                {
                    ActivePhase::AwaitingOnLoadCoordinator {
                        module, terminal, ..
                    } => (
                        module.clone(),
                        terminal
                            .take()
                            .expect("only terminal hooks rejoin the lane"),
                    ),
                    _ => unreachable!("only a hook wait can resume from the queue"),
                };
                self.finish_on_load_coordinator(
                    crate::task::OnLoadCoordinatorDestination::CodeService { operation },
                    module,
                    phase,
                );
                return;
            }
            None => return,
        };
        if !self.kernel.resident_is_alive(&queued.caller) || queued.reply.is_closed() {
            #[cfg(feature = "test-observability")]
            self.env.code_service_observation.record_terminal(
                queued.observation,
                CodeServiceTerminal::CancelledActive,
                None,
            );
            self.env
                .code_operations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .complete(self.id, queued.id);
            return;
        }
        let boot_origin = if let CodeServiceOperation::BootEnsureLoaded { origin, .. }
        | CodeServiceOperation::BootEnsureModulesLoaded { origin, .. } =
            &queued.operation
        {
            let snapshot = self.env.modules.acquire_current_dispatch_snapshot();
            if !snapshot
                .dispatch
                .values()
                .any(|module| origin.matches(module))
            {
                let _ = queued.reply.send(code_reply(
                    Err(code_service_exception("stale boot-load origin")),
                    0,
                ));
                self.env
                    .code_operations
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .complete(self.id, queued.id);
                return;
            }
            Some(origin.retain())
        } else {
            None
        };
        let boot_position =
            if let CodeServiceOperation::BootEnsureLoaded { module, .. } = &queued.operation {
                let position = self
                    .env
                    .code_server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .admit_boot_load_position(module);
                match position {
                    Ok(position) => Some(position),
                    Err(error) => {
                        let _ = queued.reply.send(code_reply(
                            Err(code_service_exception(&format!(
                                "invalid boot-load script position: {error:?}"
                            ))),
                            0,
                        ));
                        self.env
                            .code_operations
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .complete(self.id, queued.id);
                        return;
                    }
                }
            } else {
                None
            };
        let id = queued.id;

        let phase = if matches!(
            &queued.operation,
            CodeServiceOperation::FinishLoading { .. }
        ) {
            ActivePhase::PreparingFinishLoading
        } else {
            ActivePhase::Preparing
        };

        self.code_operations.active = Some(ActiveOperation {
            id,
            reply: Some(queued.reply),
            load_binary_purge: queued.load_binary_purge,
            origin_notify: queued.origin_notify,
            boot_origin,
            boot_position,
            boot_batch_positions: Vec::new(),
            boot_reductions: 0,
            phase,
            permission: None,
            #[cfg(feature = "test-observability")]
            observation: queued.observation,
            #[cfg(feature = "test-observability")]
            apply_timer: None,
        });
        self.submit_code_operation(id, queued.operation);
    }

    fn admit_code_publication(&mut self, pending: PendingActivation) -> Option<PendingActivation> {
        if self
            .code_operations
            .active
            .as_ref()
            .is_some_and(|active| active.permission.is_some())
        {
            return Some(pending);
        }
        let admission = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation);
        match admission {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => {
                self.code_operations
                    .active
                    .as_mut()
                    .expect("publication belongs to its code operation")
                    .permission = Some(permission);
                Some(pending)
            }
            dreamvm_code_server::CodePermissionAdmission::Busy(retry) => {
                self.await_module_activation(Box::pin(retry.wait()), pending);
                None
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                drop(pending);
                self.finish_code_operation(code_reply(
                    Err(code_service_exception("code server closed")),
                    0,
                ));
                None
            }
        }
    }

    fn active_code_permission(&self) -> &dreamvm_code_server::CodePermission {
        self.code_operations
            .active
            .as_ref()
            .and_then(|active| active.permission.as_ref())
            .expect("code publication owns its admitted writer permission")
    }

    fn await_module_activation(
        &mut self,
        retry: ModuleActivationRetryFuture,
        pending: PendingActivation,
    ) {
        let active = self
            .code_operations
            .active
            .as_mut()
            .expect("module activation retry belongs to an active code operation");
        drop(active.permission.take());
        active.phase = ActivePhase::AwaitingModuleActivation { retry, pending };
    }

    fn advance_awaiting_module_activation(&mut self) {
        let ready = {
            let Some(active) = self.code_operations.active.as_mut() else {
                return;
            };
            let ActivePhase::AwaitingModuleActivation { retry, .. } = &mut active.phase else {
                return;
            };
            let mut context = Context::from_waker(&self.io.sched_inbox_waker);
            matches!(retry.as_mut().poll(&mut context), Poll::Ready(()))
        };
        if !ready {
            return;
        }

        let mut active = self
            .code_operations
            .active
            .take()
            .expect("observed an active module activation retry");
        let phase = std::mem::replace(&mut active.phase, ActivePhase::Preparing);
        let ActivePhase::AwaitingModuleActivation { pending, .. } = phase else {
            unreachable!("phase was checked before taking the active operation")
        };
        self.code_operations.active = Some(active);
        let Some(pending) = self.admit_code_publication(pending) else {
            return;
        };
        match pending {
            PendingActivation::BootMany(state) => self.install_boot_many(state),
            PendingActivation::OnLoadTerminal {
                candidate,
                runner,
                module,
                continuation,
                reductions,
                phase,
            } => {
                let active = self
                    .code_operations
                    .active
                    .as_mut()
                    .expect("retained on-load operation");
                let operation = active.id;
                active.phase = ActivePhase::AwaitingOnLoadCoordinator {
                    candidate,
                    runner,
                    module: module.clone(),
                    continuation,
                    reductions,
                    terminal: None,
                };
                self.finish_on_load_coordinator(
                    crate::task::OnLoadCoordinatorDestination::CodeService { operation },
                    module,
                    phase,
                );
            }
            PendingActivation::Prepared { operation } => {
                self.apply_prepared_code_operation(operation)
            }
            PendingActivation::Single {
                kind,
                candidate,
                reductions,
            } => self.install_single_code_operation(kind, candidate, reductions),
            PendingActivation::EnsureMany {
                candidates,
                errors,
                reductions,
            } => self.install_ensure_many(candidates, errors, reductions),
            PendingActivation::EnsureHooks {
                remaining,
                errors,
                reductions,
            } => self.continue_ensure_hooks(remaining, errors, reductions),
            PendingActivation::Atomic {
                candidates,
                reductions,
            } => self.install_atomic(candidates, reductions),
            PendingActivation::Finish {
                candidates,
                claim,
                reductions,
            } => self.install_finish_loading(candidates, claim, reductions),
            PendingActivation::StickDir {
                modules,
                stick,
                reductions,
            } => self.apply_stick_dir(modules, stick, reductions),
            PendingActivation::StickModule {
                module,
                stick,
                reductions,
            } => self.apply_stick_module(module, stick, reductions),
            PendingActivation::Delete {
                module,
                raw,
                reductions,
            } => self.apply_delete(module, raw, reductions),
        }
    }

    /// Run every read-only query this scheduler owns on a blocking worker,
    /// outside the serialized lane.
    ///
    /// These never become the active operation, so they take no `ActiveClaim`
    /// and need no `complete` bookkeeping: the worker answers the caller's
    /// oneshot directly and wakes the origin scheduler.
    fn dispatch_concurrent_queries(&mut self) {
        let claimed = {
            let mut queue = self
                .env
                .code_operations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            queue.claim_concurrent_queries(self.id)
        };
        for queued in claimed {
            let native_imports = Arc::clone(&self.env.native_imports);
            let code_server = Arc::clone(&self.env.code_server);
            let path = self
                .env
                .code_path
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let accounting = Arc::clone(&self.env.vm_registries.blocking_pool);
            let QueuedOperation {
                operation,
                reply,
                origin_notify,
                #[cfg(feature = "test-observability")]
                observation,
                ..
            } = queued;
            #[cfg(feature = "test-observability")]
            let spawn_timer = self.env.code_service_observation.start_timer();
            #[cfg(feature = "test-observability")]
            let worker_observation = Arc::clone(&self.env.code_service_observation);
            #[cfg(feature = "test-observability")]
            let (worker_submission, worker_reservation) =
                worker_observation.reserve_worker(observation);
            let allocation_context = self
                .env
                .vm_registries
                .memory_accounting
                .context(dreamvm_alloc::AllocationCategory::Other);
            let work = move || {
                let _allocation_scope = allocation_context.enter();
                #[cfg(feature = "test-observability")]
                let _worker = worker_reservation.start();
                #[cfg(feature = "test-observability")]
                let preparation_timer = worker_observation.start_timer();
                let prepared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    accounting.run_tracked(|| {
                        prepare_query(
                            operation,
                            &native_imports,
                            &code_server,
                            &path,
                            #[cfg(feature = "test-observability")]
                            &worker_observation,
                            #[cfg(feature = "test-observability")]
                            observation.kind(),
                        )
                    })
                }));
                #[cfg(feature = "test-observability")]
                {
                    if prepared.is_err() {
                        worker_observation.record_worker_panic(observation);
                    }
                    let failed = !matches!(&prepared, Ok(Some(PreparedCodeOperation::Reply(_))));
                    worker_observation.record_preparation(
                        observation,
                        preparation_timer,
                        0,
                        failed,
                    );
                }
                let answer = match prepared {
                    Ok(Some(PreparedCodeOperation::Reply(reply))) => reply,
                    // `is_concurrent_query` admits only arms that
                    // `prepare_query` answers with `Reply`; anything else means
                    // the two lists drifted apart.
                    Ok(_) => code_reply(Err(code_service_exception("unrecognized code query")), 0),
                    Err(_) => {
                        code_reply(Err(code_service_exception("code query worker panicked")), 0)
                    }
                };
                #[cfg(feature = "test-observability")]
                {
                    let delivered = reply.send(answer).is_ok();
                    worker_observation.record_terminal(
                        observation,
                        if delivered {
                            CodeServiceTerminal::Reply
                        } else {
                            CodeServiceTerminal::ReplyDropped
                        },
                        None,
                    );
                }
                #[cfg(not(feature = "test-observability"))]
                let _ = reply.send(answer);
                origin_notify.notify_one();
            };
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(work);
                #[cfg(feature = "test-observability")]
                worker_submission.accepted();
            } else {
                match std::thread::Builder::new()
                    .name("dreamvm-code-query".to_string())
                    .spawn(work)
                {
                    Ok(_) => {
                        #[cfg(feature = "test-observability")]
                        worker_submission.accepted();
                    }
                    Err(error) => {
                        #[cfg(feature = "test-observability")]
                        {
                            worker_submission.spawn_failed();
                            self.env.code_service_observation.record_preparation(
                                observation,
                                spawn_timer,
                                0,
                                true,
                            );
                            self.env.code_service_observation.record_terminal(
                                observation,
                                CodeServiceTerminal::QueryWorkerSpawnFailed,
                                None,
                            );
                        }
                        tracing::warn!(%error, "could not start code-query worker");
                    }
                }
            }
        }
    }

    fn submit_code_operation(&self, id: OperationId, operation: CodeServiceOperation) {
        let code_server = Arc::clone(&self.env.code_server);
        let path = self
            .env
            .code_path
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let prepared_cache = Arc::clone(
            &self
                .env
                .code_operations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .prepared,
        );
        let native_imports = Arc::clone(&self.env.native_imports);
        let atom_table = Arc::clone(&self.env.atom_table);
        let bif_table = Arc::clone(&self.env.bifs.bif_table);
        let tx = self.io.code_operation_tx.clone();
        let notify = Arc::clone(&self.io.sched_inbox_notify);
        let accounting = Arc::clone(&self.env.vm_registries.blocking_pool);
        #[cfg(feature = "test-observability")]
        let observation = self
            .code_operations
            .active
            .as_ref()
            .expect("submitted work belongs to the active operation")
            .observation;
        #[cfg(feature = "test-observability")]
        let worker_observation = Arc::clone(&self.env.code_service_observation);
        #[cfg(feature = "test-observability")]
        let spawn_timer = worker_observation.start_timer();
        #[cfg(feature = "test-observability")]
        let (worker_submission, worker_reservation) =
            worker_observation.reserve_worker(observation);
        let allocation_context = self
            .env
            .vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Code);
        let work = move || {
            let _allocation_scope = allocation_context.enter();
            #[cfg(feature = "test-observability")]
            let _worker = worker_reservation.start();
            #[cfg(feature = "test-observability")]
            let preparation_timer = worker_observation.start_timer();
            let prepared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                accounting.run_tracked(|| {
                    prepare_operation(
                        operation,
                        native_imports,
                        code_server,
                        path,
                        prepared_cache,
                        atom_table,
                        bif_table,
                        #[cfg(feature = "test-observability")]
                        &worker_observation,
                        #[cfg(feature = "test-observability")]
                        observation.kind(),
                    )
                })
            }));
            #[cfg(feature = "test-observability")]
            if prepared.is_err() {
                worker_observation.record_worker_panic(observation);
            }
            let result =
                prepared.unwrap_or_else(|_| Err("code operation worker panicked".to_string()));
            #[cfg(feature = "test-observability")]
            worker_observation.record_preparation(
                observation,
                preparation_timer,
                prepared_module_count(&result),
                result.is_err(),
            );
            tx.send(CodeOperationPrepared { id, result });
            notify.notify_one();
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(work);
            #[cfg(feature = "test-observability")]
            worker_submission.accepted();
        } else {
            match std::thread::Builder::new()
                .name("dreamvm-code-service".to_string())
                .spawn(work)
            {
                Ok(_) => {
                    #[cfg(feature = "test-observability")]
                    worker_submission.accepted();
                }
                Err(_) => {
                    #[cfg(feature = "test-observability")]
                    {
                        worker_submission.spawn_failed();
                        self.env.code_service_observation.record_preparation(
                            observation,
                            spawn_timer,
                            0,
                            true,
                        );
                    }
                    self.io.code_operation_tx.send(CodeOperationPrepared {
                        id,
                        result: Err("could not start code-operation worker".to_string()),
                    });
                    self.io.sched_inbox_notify.notify_one();
                }
            }
        }
    }

    fn drain_code_operation_preparations(&mut self) {
        for prepared in self.io.code_operation_rx.drain() {
            let Some(active) = self.code_operations.active.as_ref() else {
                continue;
            };
            if active.id != prepared.id {
                continue;
            }
            if self
                .env
                .code_operations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_cancelled(self.id, prepared.id)
                || active.reply.as_ref().is_none_or(|reply| reply.is_closed())
            {
                // Restore any prepared claim before another scheduler takes
                // the lane and validates its waiting capabilities.
                drop(prepared.result);
                self.finish_code_operation_without_reply();
                continue;
            }
            #[cfg(feature = "test-observability")]
            {
                let active = self
                    .code_operations
                    .active
                    .as_mut()
                    .expect("preparation belongs to active code operation");
                active.apply_timer = Some(self.env.code_service_observation.start_timer());
            }
            match prepared.result {
                Ok(operation) => self.apply_prepared_code_operation(operation),
                Err(error) => {
                    self.finish_code_operation(code_reply(Err(code_service_exception(&error)), 0))
                }
            }
        }
    }

    fn apply_prepared_code_operation(&mut self, operation: PreparedCodeOperation) {
        let Some(PendingActivation::Prepared { operation }) =
            self.admit_code_publication(PendingActivation::Prepared { operation })
        else {
            return;
        };
        match operation {
            PreparedCodeOperation::BootMany(mut state) => {
                state.reductions = self
                    .code_operations
                    .active
                    .as_ref()
                    .expect("active boot operation")
                    .boot_reductions;
                self.install_boot_many(state);
            }
            PreparedCodeOperation::Reply(reply) => self.finish_code_operation(reply),
            PreparedCodeOperation::StickDir {
                modules,
                stick,
                reductions,
            } => self.apply_stick_dir(modules, stick, reductions),
            PreparedCodeOperation::StickModule {
                module,
                stick,
                reductions,
            } => self.apply_stick_module(module, stick, reductions),
            PreparedCodeOperation::AddPath {
                path,
                prepend,
                reductions,
            } => {
                let mut code_path = self
                    .env
                    .code_path
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if prepend {
                    code_path.add_patha(path);
                } else {
                    code_path.add_pathz(path);
                }
                drop(code_path);
                self.finish_code_operation(code_reply(Ok(atom("true")), reductions));
            }
            PreparedCodeOperation::AddPaths {
                paths,
                prepend,
                reductions,
            } => {
                let mut code_path = self
                    .env
                    .code_path
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if prepend {
                    for path in paths {
                        code_path.add_patha(path);
                    }
                } else {
                    code_path.add_paths(paths);
                }
                drop(code_path);
                self.finish_code_operation(code_reply(Ok(atom("ok")), reductions));
            }
            PreparedCodeOperation::ReplacePath {
                application,
                path,
                reductions,
            } => {
                self.env
                    .code_path
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .replace_path(&application, path);
                self.finish_code_operation(code_reply(Ok(atom("true")), reductions));
            }
            PreparedCodeOperation::DelPath { target, reductions } => {
                let removed = self
                    .env
                    .code_path
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .del_path(&target);
                self.finish_code_operation(code_reply(
                    Ok(atom(if removed { "true" } else { "false" })),
                    reductions,
                ));
            }
            PreparedCodeOperation::SetPath { paths, reductions } => {
                self.env
                    .code_path
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .set_path(paths);
                self.finish_code_operation(code_reply(Ok(atom("true")), reductions));
            }
            PreparedCodeOperation::Delete {
                module,
                raw,
                reductions,
            } => self.apply_delete(module, raw, reductions),
            PreparedCodeOperation::Single {
                kind,
                candidate,
                reductions,
            } => self.install_single_code_operation(kind, candidate, reductions),
            PreparedCodeOperation::EnsureMany {
                candidates,
                errors,
                reductions,
            } => self.install_ensure_many(candidates, errors, reductions),
            PreparedCodeOperation::Atomic {
                candidates,
                reductions,
            } => self.install_atomic(candidates, reductions),
            PreparedCodeOperation::Finish {
                candidates,
                claim,
                reductions,
            } => self.install_finish_loading(candidates, claim, reductions),
            PreparedCodeOperation::FinishAfterOnLoad { module } => {
                self.finish_pending_on_load(module)
            }
        }
    }

    /// Publish one exact successful `-on_load` candidate through the same
    /// serialized CodeServer and composite scheduler-registry transaction as
    /// every other explicit code operation.
    fn finish_pending_on_load(&mut self, module: Atom) {
        let outcome = self.publish_pending_on_load(self.active_code_permission(), module);
        self.finish_code_operation(code_reply(outcome, 0));
    }

    /// Shared receipt-backed publication core used by the public
    /// `finish_after_on_load/2` operation and the hidden coordinator terminal.
    pub(super) fn publish_pending_on_load(
        &self,
        permission: &dreamvm_code_server::CodePermission,
        module: Atom,
    ) -> CodeServiceOutcome {
        self.publish_on_load_candidate(permission, module, None)
    }

    pub(super) fn publish_on_load_candidate(
        &self,
        permission: &dreamvm_code_server::CodePermission,
        module: Atom,
        token: Option<StagedModuleToken>,
    ) -> CodeServiceOutcome {
        let missing = {
            let server = code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            );
            let lease = match token.as_ref() {
                Some(token) => server.acquire_pending_on_load_for_token(token),
                None => server.acquire_pending_on_load(&module),
            };
            let lease = match lease {
                Ok(lease) => lease,
                Err(_) => {
                    return Err(badarg_code_service_failure());
                }
            };
            match self.check_code_candidate(lease.module().module()) {
                Ok(missing) => missing,
                Err(error) => {
                    return Ok(self.native_import_error_term(&error));
                }
            }
        };

        let mut server = code_server_lock!(
            self.env.code_server,
            self.env.code_service_observation,
            self.active_code_service_observation_kind()
        );
        let pending_lease = match token.as_ref() {
            Some(token) => server.acquire_pending_on_load_for_token(token),
            None => server.acquire_pending_on_load(&module),
        };
        let pending_lease = match pending_lease {
            Ok(lease) => lease,
            Err(_) => return Err(badarg_code_service_failure()),
        };
        let activated = [Arc::clone(pending_lease.activated_owner())];
        let prepared_registration = match self
            .env
            .modules
            .prepare_registration_batch(&activated, true)
        {
            Ok(prepared) => prepared,
            Err(crate::module_registry::ModuleRegistrationBatchPreparationError::Foreign(
                error,
            )) => {
                panic!("CodeServer staged a foreign dispatch owner: {error}")
            }
            Err(crate::module_registry::ModuleRegistrationBatchPreparationError::Storage) => {
                drop(server);
                drop(pending_lease);
                return Err(system_limit_code_service_failure());
            }
        };
        let boot_notice = match (token.as_ref(), self.code_operations.active.as_ref()) {
            (Some(token), Some(active)) if active.boot_origin.is_some() => {
                match server.prepare_boot_loaded_notification(
                    token,
                    active
                        .boot_position
                        .as_ref()
                        .expect("hook retains its authored boot position"),
                ) {
                    Ok(notice) => notice,
                    Err(_) => return Err(system_limit_code_service_failure()),
                }
            }
            _ => None,
        };
        let link_publication = server.suspend_call_link_admission();
        let committed = match token {
            Some(token) => {
                let mut tokens = vec![token];
                server
                    .commit_staged_modules_for_publication(permission, &mut tokens)
                    .map(|(results, receipt)| (results.into_iter().next(), receipt))
            }
            None => server
                .commit_pending_on_load_for_publication(permission, &module)
                .map(|(result, receipt)| (Some(result), receipt)),
        };
        let (_, generation_receipt) = match committed {
            Ok(committed) => committed,
            Err(_) => {
                drop(prepared_registration);
                drop(server);
                drop(pending_lease);
                return Err(badarg_code_service_failure());
            }
        };
        if let Some(notice) = boot_notice {
            server
                .commit_boot_loaded_notification(notice)
                .expect("reserved on-load boot notice joins callable publication");
        }
        let current = server
            .current_module(&module)
            .expect("the exact pending on-load commit installs current dispatch authority");
        assert!(
            std::ptr::eq(current, activated[0].as_ref()),
            "prepared pending owner becomes current"
        );
        self.env
            .native_imports
            .record_module_reload(module.as_str(), &missing);
        server
            .finish_generation_publication(generation_receipt)
            .unwrap_or_else(|error| {
                panic!("committed on-load generation must seal under its lock: {error}")
            });
        let (_, trace_retirement) = prepared_registration.commit();
        drop(link_publication);
        drop(server);
        trace_retirement
            .retire()
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        drop(pending_lease);
        Ok(atom("true"))
    }

    fn apply_stick_dir(&mut self, modules: Vec<Atom>, stick: bool, reductions: u32) {
        let mut server = code_server_lock!(
            self.env.code_server,
            self.env.code_service_observation,
            self.active_code_service_observation_kind()
        );
        if let Some(retry) = modules
            .iter()
            .find_map(|module| server.module_activation_retry(module))
        {
            drop(server);
            self.await_module_activation(
                module_activation_retry_future(retry),
                PendingActivation::StickDir {
                    modules,
                    stick,
                    reductions,
                },
            );
            return;
        }
        for module in modules {
            let result = if stick {
                server.stick_module(module)
            } else {
                server.unstick_module(&module)
            };
            result.expect("stick-dir reservation preflight holds the code-server lock");
        }
        drop(server);
        self.finish_code_operation(code_reply(Ok(atom("ok")), reductions));
    }

    fn apply_stick_module(&mut self, module: Atom, stick: bool, reductions: u32) {
        let mut server = code_server_lock!(
            self.env.code_server,
            self.env.code_service_observation,
            self.active_code_service_observation_kind()
        );
        if let Some(retry) = server.module_activation_retry(&module) {
            drop(server);
            self.await_module_activation(
                module_activation_retry_future(retry),
                PendingActivation::StickModule {
                    module,
                    stick,
                    reductions,
                },
            );
            return;
        }
        let result = if stick {
            server.stick_module(module)
        } else {
            server.unstick_module(&module)
        };
        result.expect("stick-module reservation preflight holds the code-server lock");
        drop(server);
        self.finish_code_operation(code_reply(Ok(atom("true")), reductions));
    }

    fn apply_delete(&mut self, module: Atom, raw: bool, reductions: u32) {
        use dreamvm_code_server::DeleteResult;

        let mut server = code_server_lock!(
            self.env.code_server,
            self.env.code_service_observation,
            self.active_code_service_observation_kind()
        );
        if let Some(retry) = server.module_activation_retry(&module) {
            drop(server);
            self.await_module_activation(
                module_activation_retry_future(retry),
                PendingActivation::Delete {
                    module,
                    raw,
                    reductions,
                },
            );
            return;
        }
        let outcome = match server.delete_current(self.active_code_permission(), &module) {
            Ok(outcome) => outcome,
            Err(error) => {
                drop(server);
                self.finish_code_operation(code_reply(
                    Err(code_service_exception(&format!(
                        "code deletion refused: {error:?}"
                    ))),
                    reductions,
                ));
                return;
            }
        };
        drop(server);
        let result = match outcome {
            DeleteResult::Deleted => {
                if let Some(module_index) = self.env.atom_table.existing(module.as_str()) {
                    self.env.modules.remove(&module_index);
                }
                Ok(atom("true"))
            }
            DeleteResult::NotLoaded if raw => Ok(atom("undefined")),
            DeleteResult::OldOccupied | DeleteResult::NifLoadInFlight if raw => {
                Err(badarg_code_service_failure())
            }
            DeleteResult::NotLoaded | DeleteResult::OldOccupied | DeleteResult::NifLoadInFlight => {
                Ok(atom("false"))
            }
            DeleteResult::ActivationReserved => {
                unreachable!("delete preflight holds the code-server lock")
            }
        };
        self.finish_code_operation(code_reply(result, reductions));
    }

    fn install_single_code_operation(
        &mut self,
        kind: SingleLoadKind,
        prepared: PreparedCandidate,
        reductions: u32,
    ) {
        if matches!(kind, SingleLoadKind::Ensure)
            && code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            )
            .is_loaded(&prepared.module)
        {
            self.finish_code_operation(code_reply(
                Ok(module_success(prepared.module.clone())),
                reductions,
            ));
            return;
        }
        let auto_purge = matches!(kind, SingleLoadKind::LoadBinaryAutoPurge);
        if !auto_purge
            && code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            )
            .is_sticky(&prepared.module)
        {
            self.finish_code_operation(code_reply(Ok(code_error("sticky_directory")), reductions));
            return;
        }
        if let Err(error) = self.check_code_candidate(&prepared.candidate) {
            self.finish_code_operation(code_reply(
                Ok(self.native_import_error_term(&error)),
                reductions,
            ));
            return;
        }
        if auto_purge {
            let mut server = code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            );
            match server.load_binary_stage_state(&prepared.module) {
                dreamvm_code_server::LoadBinaryStageState::ActivationReserved(retry) => {
                    drop(server);
                    self.await_module_activation(
                        module_activation_retry_future(retry),
                        PendingActivation::Single {
                            kind,
                            candidate: prepared,
                            reductions,
                        },
                    );
                    return;
                }
                dreamvm_code_server::LoadBinaryStageState::OccupiedOld => {
                    drop(server);
                    self.await_load_binary_purge(prepared, reductions, None);
                    return;
                }
                dreamvm_code_server::LoadBinaryStageState::PurgePending(retry)
                | dreamvm_code_server::LoadBinaryStageState::PurgeKilling(retry) => {
                    drop(server);
                    self.await_load_binary_purge(prepared, reductions, Some(retry));
                    return;
                }
                dreamvm_code_server::LoadBinaryStageState::PendingCandidate => {
                    drop(server);
                    self.finish_code_operation(code_reply(
                        Ok(code_error("pending_on_load")),
                        reductions,
                    ));
                    return;
                }
                dreamvm_code_server::LoadBinaryStageState::PurgeRetiring => {
                    drop(server);
                    self.finish_code_operation(code_reply(
                        Ok(code_error("not_purged")),
                        reductions,
                    ));
                    return;
                }
                dreamvm_code_server::LoadBinaryStageState::Ready => {}
            }
            if server.is_sticky(&prepared.module) {
                drop(server);
                self.finish_code_operation(code_reply(
                    Ok(code_error("sticky_directory")),
                    reductions,
                ));
                return;
            }
        }
        let staged = match self.activate_code_candidate(&prepared) {
            ModuleActivationAttempt::Staged(staged) => staged,
            ModuleActivationAttempt::Retry(retry) => {
                self.await_module_activation(
                    retry,
                    PendingActivation::Single {
                        kind,
                        candidate: prepared,
                        reductions,
                    },
                );
                return;
            }
            ModuleActivationAttempt::Rejected(errors)
                if auto_purge
                    && errors.len() == 1
                    && matches!(errors[0], StageModuleError::NotPurged { .. }) =>
            {
                let state = code_server_lock!(
                    self.env.code_server,
                    self.env.code_service_observation,
                    self.active_code_service_observation_kind()
                )
                .load_binary_stage_state(&prepared.module);
                match state {
                    dreamvm_code_server::LoadBinaryStageState::ActivationReserved(retry) => {
                        self.await_module_activation(
                            module_activation_retry_future(retry),
                            PendingActivation::Single {
                                kind,
                                candidate: prepared,
                                reductions,
                            },
                        );
                    }
                    dreamvm_code_server::LoadBinaryStageState::OccupiedOld => {
                        self.await_load_binary_purge(prepared, reductions, None);
                    }
                    dreamvm_code_server::LoadBinaryStageState::PurgePending(retry)
                    | dreamvm_code_server::LoadBinaryStageState::PurgeKilling(retry) => {
                        self.await_load_binary_purge(prepared, reductions, Some(retry));
                    }
                    dreamvm_code_server::LoadBinaryStageState::Ready
                    | dreamvm_code_server::LoadBinaryStageState::PendingCandidate
                    | dreamvm_code_server::LoadBinaryStageState::PurgeRetiring => {
                        self.finish_code_operation(code_reply(
                            Ok(code_error("not_purged")),
                            reductions,
                        ));
                    }
                }
                return;
            }
            ModuleActivationAttempt::Rejected(errors) => {
                let error = errors
                    .first()
                    .expect("a rejected single activation retains one error");
                self.finish_code_operation(code_reply(single_stage_error(error), reductions));
                return;
            }
            #[cfg(target_pointer_width = "64")]
            ModuleActivationAttempt::Failed(outcome) => {
                self.finish_code_operation(code_reply(outcome, reductions));
                return;
            }
        };
        let success = module_success(prepared.module.clone());
        drop(prepared);
        if let Some(on_load) = staged.on_load.clone() {
            debug_assert_eq!(
                staged
                    .activated
                    .module()
                    .resolve_function(on_load.function.atom(), 0),
                Some(on_load.entry_ip),
                "staged on-load entry changed after activation"
            );
            let module = staged.module.clone();
            let token = staged.token;
            self.start_on_load_coordinator(
                module,
                token,
                OnLoadContinuation::Single {
                    success,
                    failure: code_error("on_load_failure"),
                },
                reductions,
            );
            return;
        }
        let reply = match self
            .commit_code_service_candidates(self.active_code_permission(), vec![staged])
        {
            Ok(()) => code_reply(Ok(success), reductions),
            Err(error) => code_reply(Err(code_service_exception(&error)), reductions),
        };
        self.finish_code_operation(reply);
    }

    fn await_load_binary_purge(
        &mut self,
        candidate: PreparedCandidate,
        reductions: u32,
        existing_purge: Option<dreamvm_code_server::CallableGenerationRetry>,
    ) {
        let active = self
            .code_operations
            .active
            .as_mut()
            .expect("validated load-binary candidate belongs to an active operation");
        let control = active
            .load_binary_purge
            .as_ref()
            .expect("load-binary auto-purge carries its private control");
        let requested = match existing_purge {
            Some(retry) => control.wait_for_existing_purge(retry),
            None => control.request_purge(),
        };
        if !requested {
            self.finish_code_operation(code_reply(Ok(code_error("not_purged")), reductions));
            return;
        }
        // Purge and its continuations acquire their own mutation admission.
        drop(active.permission.take());
        active.phase = ActivePhase::AwaitingLoadBinaryPurge {
            candidate,
            reductions,
        };
        let marker = code_reply(
            Ok(atom(dreamvm_interp::LOAD_BINARY_PURGE_REQUIRED_MARKER)),
            0,
        );
        if let Some(reply) = active.reply.take() {
            let _ = reply.send(marker);
        }
        active.origin_notify.notify_one();
    }

    fn advance_awaiting_load_binary_purge(&mut self) {
        let Some(active) = self.code_operations.active.as_ref() else {
            return;
        };
        let ActivePhase::AwaitingLoadBinaryPurge { .. } = active.phase else {
            return;
        };
        let decision = active
            .load_binary_purge
            .as_ref()
            .expect("awaiting load-binary purge retains its control")
            .decision();
        if decision == dreamvm_interp::LoadBinaryPurgeDecision::Waiting {
            return;
        }

        let mut active = self
            .code_operations
            .active
            .take()
            .expect("observed active load-binary purge operation");
        let phase = std::mem::replace(&mut active.phase, ActivePhase::Preparing);
        let ActivePhase::AwaitingLoadBinaryPurge {
            candidate,
            reductions,
        } = phase
        else {
            unreachable!("phase was checked before taking the active operation")
        };
        self.code_operations.active = Some(active);
        match decision {
            dreamvm_interp::LoadBinaryPurgeDecision::Continue => {
                let Some(PendingActivation::Single {
                    kind,
                    candidate,
                    reductions,
                }) = self.admit_code_publication(PendingActivation::Single {
                    kind: SingleLoadKind::LoadBinaryAutoPurge,
                    candidate,
                    reductions,
                })
                else {
                    return;
                };
                self.install_single_code_operation(kind, candidate, reductions);
            }
            dreamvm_interp::LoadBinaryPurgeDecision::Abort => {
                self.finish_code_operation(code_reply(Ok(code_error("not_purged")), reductions))
            }
            dreamvm_interp::LoadBinaryPurgeDecision::Waiting => {
                unreachable!("waiting decision returned above")
            }
        }
    }

    fn install_boot_many(&mut self, state: BootLoadState) {
        let Some(PendingActivation::BootMany(mut state)) =
            self.admit_code_publication(PendingActivation::BootMany(state))
        else {
            return;
        };
        loop {
            // An unresolved duplicate ends a normal chunk.
            // Hooks and preparation failures also wait for the earlier prefix.
            // A reservation retry retains the exact admitted chunk. Later
            // authored positions wait until that chunk reaches publication.
            if state.ready.is_empty() {
                while let Some((module, result)) = state.remaining.front() {
                    let barrier = match result {
                        Ok(Some(candidate)) => {
                            let server = self
                                .env
                                .code_server
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            candidate.info.on_load.is_some()
                                || server.module_activation_retry(module).is_some()
                                || server.pending_module(module).is_some()
                                || server.is_sticky(module)
                                || !server.can_load(module)
                                || self.check_code_candidate(&candidate.candidate).is_err()
                        }
                        Ok(None) => !self
                            .env
                            .code_server
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .is_loaded(module),
                        Err(_) => true,
                    };
                    if !state.ready.is_empty() && (state.ready[0].info.on_load.is_some() || barrier)
                    {
                        break;
                    }
                    let (module, result) =
                        state.remaining.pop_front().expect("observed boot member");
                    let position = self
                        .env
                        .code_server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .admit_boot_load_position(&module);
                    let position = match position {
                        Ok(position) => position,
                        Err(error) => {
                            self.finish_code_operation(code_reply(
                                Err(code_service_exception(&format!(
                                    "invalid boot-load script position: {error:?}"
                                ))),
                                state.reductions,
                            ));
                            return;
                        }
                    };
                    state.reductions = state.reductions.saturating_add(1);
                    if self
                        .env
                        .code_server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_loaded(&module)
                    {
                        continue;
                    }
                    match result {
                        Ok(Some(candidate)) => {
                            state.positions.push(position);
                            state.ready.push(candidate);
                            if barrier {
                                break;
                            }
                        }
                        Ok(None) => {}
                        Err(reason) => {
                            self.finish_code_operation(code_reply(
                                Ok(error_list(vec![(module, reason)])),
                                state.reductions,
                            ));
                            return;
                        }
                    }
                }
            }
            if state.ready.is_empty() {
                self.finish_code_operation(code_reply(Ok(atom("ok")), state.reductions));
                return;
            }
            for candidate in &state.ready {
                if let Err(error) = self.check_code_candidate(&candidate.candidate) {
                    self.finish_code_operation(code_reply(
                        Ok(self.native_import_error_term(&error)),
                        state.reductions,
                    ));
                    return;
                }
            }
            let staged = match self.activate_code_candidate_batch(&state.ready) {
                ModuleActivationAttempt::Staged(staged) => staged,
                ModuleActivationAttempt::Retry(retry) => {
                    self.await_module_activation(retry, PendingActivation::BootMany(state));
                    return;
                }
                ModuleActivationAttempt::Rejected(errors) => {
                    let error = errors
                        .first()
                        .expect("rejected boot activation names a cause");
                    let outcome = if stage_module_error_is_system_limit(error) {
                        Err(system_limit_code_service_failure())
                    } else {
                        Ok(error_list(vec![(
                            stage_module_error_module(error)
                                .expect("module failure")
                                .clone(),
                            stage_module_error_reason(error),
                        )]))
                    };
                    self.finish_code_operation(code_reply(outcome, state.reductions));
                    return;
                }
                #[cfg(target_pointer_width = "64")]
                ModuleActivationAttempt::Failed(outcome) => {
                    self.finish_code_operation(code_reply(outcome, state.reductions));
                    return;
                }
            };
            state.ready.clear();
            let active = self
                .code_operations
                .active
                .as_mut()
                .expect("boot operation stays active");
            active.boot_position = None;
            active.boot_batch_positions = std::mem::take(&mut state.positions);
            if staged.len() == 1 && staged[0].on_load.is_some() {
                let candidate = staged.into_iter().next().expect("one hook");
                let module = candidate.module;
                active.boot_position = active.boot_batch_positions.pop();
                let reductions = state.reductions;
                self.start_on_load_coordinator(
                    module.clone(),
                    candidate.token,
                    OnLoadContinuation::BootMany { module, state },
                    reductions,
                );
                return;
            }
            if let Err(error) =
                self.commit_code_service_candidates(self.active_code_permission(), staged)
            {
                self.finish_code_operation(code_reply(
                    Err(code_service_exception(&error)),
                    state.reductions,
                ));
                return;
            }
        }
    }

    fn install_ensure_many(
        &mut self,
        candidates: Vec<PreparedCandidate>,
        mut errors: Vec<(Atom, &'static str)>,
        reductions: u32,
    ) {
        // Normal candidates are committed first, matching OTP's
        // `finish_loading(Normal, true)`. Hook-bearing candidates then run one
        // at a time; each generation becomes callable only after its own hook
        // returns `ok`.
        let mut on_load = VecDeque::new();
        let mut normal = Vec::new();
        for candidate in candidates {
            if candidate.info.on_load.is_some() {
                on_load.push_back(candidate);
            } else {
                normal.push(candidate);
            }
        }
        normal.retain(|candidate| {
            !code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            )
            .is_loaded(&candidate.module)
        });
        for candidate in &normal {
            match self.check_code_candidate(&candidate.candidate) {
                Ok(_) => {}
                Err(error) => {
                    tracing::debug!(target: "dreamvm_sched::code_service",
                        module = %candidate.module, %error,
                        "ensure_modules_loaded native import refusal");
                    self.finish_code_operation(code_reply(
                        Ok(self.native_import_error_term(&error)),
                        reductions,
                    ));
                    return;
                }
            }
        }

        let finish_error_start = errors.len();
        let reservation_retry = {
            let server = code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            );
            normal.retain(|candidate| !server.is_loaded(&candidate.module));
            let mut retry = None;
            for candidate in &normal {
                if let Some(reserved) = server.module_activation_retry(&candidate.module) {
                    retry = Some(reserved);
                    break;
                }
                if server.pending_module(&candidate.module).is_some() {
                    errors.push((candidate.module.clone(), "pending_on_load"));
                } else if server.is_sticky(&candidate.module) {
                    errors.push((candidate.module.clone(), "sticky_directory"));
                } else if !server.can_load(&candidate.module) {
                    errors.push((candidate.module.clone(), "not_purged"));
                }
            }
            retry
        };
        if let Some(retry) = reservation_retry {
            errors.truncate(finish_error_start);
            let mut candidates = normal;
            candidates.extend(on_load);
            self.await_module_activation(
                module_activation_retry_future(retry),
                PendingActivation::EnsureMany {
                    candidates,
                    errors,
                    reductions,
                },
            );
            return;
        }
        if errors.len() != finish_error_start {
            self.continue_ensure_hooks(on_load, errors, reductions);
            return;
        }

        if !normal.is_empty() {
            let staged = match self.activate_code_candidate_batch(&normal) {
                ModuleActivationAttempt::Staged(staged) => staged,
                ModuleActivationAttempt::Retry(retry) => {
                    errors.truncate(finish_error_start);
                    let mut candidates = normal;
                    candidates.extend(on_load);
                    self.await_module_activation(
                        retry,
                        PendingActivation::EnsureMany {
                            candidates,
                            errors,
                            reductions,
                        },
                    );
                    return;
                }
                ModuleActivationAttempt::Rejected(rejected) => {
                    if rejected.iter().any(stage_module_error_is_system_limit) {
                        self.finish_code_operation(code_reply(
                            Err(system_limit_code_service_failure()),
                            reductions,
                        ));
                        return;
                    }
                    errors.extend(rejected.into_iter().map(|error| {
                        (
                            stage_module_error_module(&error)
                                .expect("a non-resource activation error names its module")
                                .clone(),
                            stage_module_error_reason(&error),
                        )
                    }));
                    self.continue_ensure_hooks(on_load, errors, reductions);
                    return;
                }
                #[cfg(target_pointer_width = "64")]
                ModuleActivationAttempt::Failed(outcome) => {
                    self.finish_code_operation(code_reply(outcome, reductions));
                    return;
                }
            };
            drop(normal);
            if let Err(error) =
                self.commit_code_service_candidates(self.active_code_permission(), staged)
            {
                self.finish_code_operation(code_reply(
                    Err(code_service_exception(&error)),
                    reductions,
                ));
                return;
            }
        }
        self.continue_ensure_hooks(on_load, errors, reductions);
    }

    fn continue_ensure_hooks(
        &mut self,
        remaining: VecDeque<PreparedCandidate>,
        errors: Vec<(Atom, &'static str)>,
        reductions: u32,
    ) {
        let Some(PendingActivation::EnsureHooks {
            mut remaining,
            mut errors,
            reductions,
        }) = self.admit_code_publication(PendingActivation::EnsureHooks {
            remaining,
            errors,
            reductions,
        })
        else {
            return;
        };
        while let Some(candidate) = remaining.pop_front() {
            let module = candidate.module.clone();
            if code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            )
            .is_loaded(&module)
            {
                continue;
            }
            if let Err(error) = self.check_code_candidate(&candidate.candidate) {
                self.finish_code_operation(code_reply(
                    Ok(self.native_import_error_term(&error)),
                    reductions,
                ));
                return;
            }
            match self.activate_code_candidate(&candidate) {
                ModuleActivationAttempt::Staged(staged) => {
                    drop(candidate);
                    let hook = staged
                        .on_load
                        .as_ref()
                        .expect("partitioned on_load candidate retains its hook");
                    debug_assert_eq!(
                        staged
                            .activated
                            .module()
                            .resolve_function(hook.function.atom(), 0),
                        Some(hook.entry_ip),
                        "staged ensure-many on-load entry changed after activation"
                    );
                    let token = staged.token;
                    self.start_on_load_coordinator(
                        module.clone(),
                        token,
                        OnLoadContinuation::EnsureMany {
                            module,
                            remaining,
                            errors,
                        },
                        reductions,
                    );
                    return;
                }
                ModuleActivationAttempt::Retry(retry) => {
                    remaining.push_front(candidate);
                    self.await_module_activation(
                        retry,
                        PendingActivation::EnsureHooks {
                            remaining,
                            errors,
                            reductions,
                        },
                    );
                    return;
                }
                ModuleActivationAttempt::Rejected(rejected) => {
                    if rejected.iter().any(stage_module_error_is_system_limit) {
                        self.finish_code_operation(code_reply(
                            Err(system_limit_code_service_failure()),
                            reductions,
                        ));
                        return;
                    }
                    errors.extend(rejected.into_iter().map(|error| {
                        (
                            stage_module_error_module(&error)
                                .expect("a non-resource activation error names its module")
                                .clone(),
                            stage_module_error_reason(&error),
                        )
                    }));
                }
                #[cfg(target_pointer_width = "64")]
                ModuleActivationAttempt::Failed(outcome) => {
                    self.finish_code_operation(code_reply(outcome, reductions));
                    return;
                }
            }
        }
        self.finish_code_operation(code_reply(
            Ok(if errors.is_empty() {
                atom("ok")
            } else {
                error_list(errors)
            }),
            reductions,
        ));
    }

    fn install_atomic(&mut self, candidates: Vec<PreparedCandidate>, reductions: u32) {
        for candidate in &candidates {
            match self.check_code_candidate(&candidate.candidate) {
                Ok(_) => {}
                Err(error) => {
                    self.finish_code_operation(code_reply(
                        Ok(self.native_import_error_term(&error)),
                        reductions,
                    ));
                    return;
                }
            }
        }
        let staged = match self.activate_code_candidate_batch(&candidates) {
            ModuleActivationAttempt::Staged(staged) => staged,
            ModuleActivationAttempt::Retry(retry) => {
                self.await_module_activation(
                    retry,
                    PendingActivation::Atomic {
                        candidates,
                        reductions,
                    },
                );
                return;
            }
            ModuleActivationAttempt::Rejected(errors) => {
                self.finish_code_operation(code_reply(atomic_stage_errors(errors), reductions));
                return;
            }
            #[cfg(target_pointer_width = "64")]
            ModuleActivationAttempt::Failed(outcome) => {
                self.finish_code_operation(code_reply(outcome, reductions));
                return;
            }
        };
        drop(candidates);
        let reply = match self.commit_code_service_candidates(self.active_code_permission(), staged)
        {
            Ok(()) => code_reply(Ok(atom("ok")), reductions),
            Err(error) => code_reply(Err(code_service_exception(&error)), reductions),
        };
        self.finish_code_operation(reply);
    }

    fn install_finish_loading(
        &mut self,
        candidates: Vec<PreparedCandidate>,
        claim: dreamvm_bif_erlang::prepared_code::PreparedCodeBatchClaim,
        reductions: u32,
    ) {
        // `code_server:finish_loading/3` rejects a whole batch with pending
        // on-load first and sticky second. Only then does the ERTS primitive
        // apply its own full-list order: multi-module on-load, duplicate, and
        // occupied-old validation. Retain the prepared-code claim through
        // every rejecting or retrying arm so no handle is partially consumed.
        let (pending, sticky, reservation_retry, not_purged) = {
            let server = code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            );
            let pending = candidates
                .iter()
                .filter(|candidate| server.pending_module(&candidate.module).is_some())
                .map(|candidate| candidate.module.clone())
                .collect::<Vec<_>>();
            let sticky = if pending.is_empty() {
                candidates
                    .iter()
                    .filter(|candidate| server.is_sticky(&candidate.module))
                    .map(|candidate| candidate.module.clone())
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let retry = candidates
                .iter()
                .find_map(|candidate| server.module_activation_retry(&candidate.module));
            let not_purged = if pending.is_empty() && sticky.is_empty() && retry.is_none() {
                candidates
                    .iter()
                    .filter(|candidate| !server.can_load(&candidate.module))
                    .map(|candidate| candidate.module.clone())
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            (pending, sticky, retry, not_purged)
        };
        if !pending.is_empty() {
            drop(claim);
            self.finish_code_operation(code_reply(
                Ok(module_exception("pending_on_load", pending)),
                reductions,
            ));
            return;
        }
        if !sticky.is_empty() {
            drop(claim);
            self.finish_code_operation(code_reply(
                Ok(module_exception("sticky_directory", sticky)),
                reductions,
            ));
            return;
        }
        if candidates.len() > 1
            && candidates
                .iter()
                .any(|candidate| candidate.info.on_load.is_some())
        {
            drop(claim);
            self.finish_code_operation(code_reply(
                Err(system_limit_code_service_failure()),
                reductions,
            ));
            return;
        }
        let duplicates = repeated_modules(candidates.iter().map(|candidate| &candidate.module));
        if !duplicates.is_empty() {
            drop(claim);
            self.finish_code_operation(code_reply(
                Ok(module_exception("duplicated", duplicates)),
                reductions,
            ));
            return;
        }
        if let Some(retry) = reservation_retry {
            self.await_module_activation(
                module_activation_retry_future(retry),
                PendingActivation::Finish {
                    candidates,
                    claim,
                    reductions,
                },
            );
            return;
        }
        if !not_purged.is_empty() {
            drop(claim);
            self.finish_code_operation(code_reply(
                Ok(module_exception("not_purged", not_purged)),
                reductions,
            ));
            return;
        }

        for candidate in &candidates {
            match self.check_code_candidate(&candidate.candidate) {
                Ok(_) => {}
                Err(error) => {
                    drop(claim);
                    self.finish_code_operation(code_reply(
                        Ok(self.native_import_error_term(&error)),
                        reductions,
                    ));
                    return;
                }
            }
        }

        let mut staged = match self.activate_code_candidate_batch(&candidates) {
            ModuleActivationAttempt::Staged(staged) => staged,
            ModuleActivationAttempt::Retry(retry) => {
                self.await_module_activation(
                    retry,
                    PendingActivation::Finish {
                        candidates,
                        claim,
                        reductions,
                    },
                );
                return;
            }
            ModuleActivationAttempt::Rejected(errors) => {
                drop(claim);
                self.finish_code_operation(code_reply(
                    finish_loading_stage_errors(errors),
                    reductions,
                ));
                return;
            }
            #[cfg(target_pointer_width = "64")]
            ModuleActivationAttempt::Failed(outcome) => {
                drop(claim);
                self.finish_code_operation(code_reply(outcome, reductions));
                return;
            }
        };
        drop(candidates);
        if staged.len() == 1 && staged[0].on_load.is_some() {
            let staged = staged
                .pop()
                .expect("the single on-load finish candidate was observed");
            let module = staged.module.clone();
            debug_assert!(staged.on_load.is_some());
            // The pending CodeServer slot owns the exact activated candidate.
            // Dropping the scheduler's observation and move-only token neither
            // commits nor aborts it; the public OTP continuation now owns the
            // next transition through call_on_load_function/1 and
            // finish_after_on_load/2.
            drop(staged);
            claim.commit();
            self.finish_code_operation(code_reply(
                Ok(module_exception("on_load", [module])),
                reductions,
            ));
            return;
        }
        let reply = match self.commit_code_service_candidates(self.active_code_permission(), staged)
        {
            Ok(()) => {
                claim.commit();
                code_reply(Ok(atom("ok")), reductions)
            }
            Err(error) => {
                drop(claim);
                code_reply(Err(code_service_exception(&error)), reductions)
            }
        };
        self.finish_code_operation(reply);
    }

    fn native_import_error_term(
        &self,
        error: &dreamvm_nif::imports::StrictImportViolation,
    ) -> CodeServiceValue {
        {
            CodeServiceValue::NativeImports(
                error
                    .missing
                    .iter()
                    .map(|registration| NativeImportMfa {
                        module: Atom::known(registration.module),
                        function: Atom::known(registration.function),
                        arity: i64::from(registration.arity),
                    })
                    .collect(),
            )
        }
    }

    fn start_on_load_coordinator(
        &mut self,
        module: Atom,
        token: StagedModuleToken,
        continuation: OnLoadContinuation,
        reductions: u32,
    ) {
        drop(
            self.code_operations
                .active
                .as_mut()
                .and_then(|active| active.permission.take()),
        );
        let active = self
            .code_operations
            .active
            .as_mut()
            .expect("on-load staging belongs to an active operation");
        active.phase = ActivePhase::AwaitingOnLoadCoordinator {
            candidate: Arc::new(token),
            runner: None,
            module,
            continuation,
            reductions,
            terminal: None,
        };
        self.advance_awaiting_on_load_coordinator();
        self.park_waiting_on_load_operation();
    }

    /// Admit one hidden coordinator from the VM's exact activated owner.
    ///
    /// Direct publication and task initialization happen on this scheduler
    /// thread without yielding between them. A fixed-home child cannot run
    /// before this method returns, while cross-scheduler work can only stage
    /// signals for the newly published pid.
    pub(super) fn try_spawn_on_load_coordinator(
        &mut self,
        module: Atom,
        destination: crate::task::OnLoadCoordinatorDestination,
    ) -> Result<DreamPid, (DirectSpawnError, crate::task::OnLoadCoordinatorDestination)> {
        self.try_spawn_on_load_coordinator_entry(module, destination, false)
    }

    fn try_spawn_failed_on_load_coordinator(
        &mut self,
        module: Atom,
        destination: crate::task::OnLoadCoordinatorDestination,
    ) -> Result<DreamPid, (DirectSpawnError, crate::task::OnLoadCoordinatorDestination)> {
        self.try_spawn_on_load_coordinator_entry(module, destination, true)
    }

    fn try_spawn_on_load_coordinator_entry(
        &mut self,
        module: Atom,
        destination: crate::task::OnLoadCoordinatorDestination,
        recover_failed: bool,
    ) -> Result<DreamPid, (DirectSpawnError, crate::task::OnLoadCoordinatorDestination)> {
        let owner = self
            .env
            .on_load_coordinator_module()
            .expect("the hidden on-load coordinator owner is installed before scheduling");
        let function_name = if recover_failed {
            crate::on_load::COORDINATOR_RECOVER
        } else {
            crate::on_load::COORDINATOR_RUN
        };
        let function = self
            .env
            .atom_table
            .existing(function_name)
            .expect("the activated coordinator published its function atom");

        let entry = EntryPoint {
            function,
            args: vec![OwnedTerm::portable_atom(module.clone())],
        };
        let candidate = if recover_failed {
            None
        } else {
            match &destination {
                crate::task::OnLoadCoordinatorDestination::CodeService { operation } => self
                    .code_operations
                    .operation(*operation)
                    .and_then(|active| match &active.phase {
                        ActivePhase::AwaitingOnLoadCoordinator { candidate, .. } => {
                            Some(Arc::clone(candidate))
                        }
                        _ => None,
                    }),
                crate::task::OnLoadCoordinatorDestination::Autoload { intent, .. } => self
                    .env
                    .atom_table
                    .existing(module.as_str())
                    .and_then(|index| {
                        self.env
                            .autoload
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .coordinator_candidate(&index, *intent)
                    }),
            }
        };
        self.try_spawn_activated_on_load_coordinator(
            owner,
            entry,
            module,
            candidate,
            destination,
            recover_failed,
        )
    }

    /// Qualify the internal CPC dependency of this original trapped client.
    pub(super) fn retained_load_code_check_coordinator(
        &self,
        caller: &DreamPid,
    ) -> Option<(Atom, DreamPid)> {
        if !self
            .kernel
            .with_beam_task(caller, |task| {
                task.interp.has_retained_load_binary_signal_barrier()
            })
            .unwrap_or(false)
        {
            return None;
        }
        let queue = self
            .env
            .code_operations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = self
            .code_operations
            .active
            .iter()
            .chain(self.code_operations.on_load.iter())
            .find(|operation| {
                queue
                    .retained_claim(self.id, operation.id)
                    .is_some_and(|claim| &claim.caller == caller)
            })?;
        active.load_binary_purge.as_ref()?;
        let ActivePhase::AwaitingOnLoadCoordinator {
            module,
            runner: Some(runner),
            ..
        } = &active.phase
        else {
            return None;
        };
        drop(queue);
        let runner_matches = self
            .kernel
            .with_beam_task(runner, |task| {
                matches!(task.on_load_destination.as_ref(),
                Some(crate::task::OnLoadCoordinatorDestination::CodeService { operation })
                if *operation == active.id)
                    && task.interp.on_load_coordinator().is_some_and(|state| {
                        state.module() == module
                            && state.phase()
                                == dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed
                    })
            })
            .unwrap_or(false);
        runner_matches.then(|| (module.clone(), runner.clone()))
    }

    fn park_waiting_on_load_operation(&mut self) {
        let Some(active) = self.code_operations.active.as_ref() else {
            return;
        };
        if !matches!(
            active.phase,
            ActivePhase::AwaitingOnLoadCoordinator { terminal: None, .. }
        ) {
            return;
        }
        if self.code_operations.on_load.try_reserve(1).is_err() {
            return;
        }
        let mut queue = self
            .env
            .code_operations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queue.on_load.try_reserve(1).is_err() {
            return;
        }
        let operation = self
            .code_operations
            .active
            .take()
            .expect("checked hook wait");
        assert!(
            operation.permission.is_none(),
            "hook execution holds no mutation permission"
        );
        queue.park_on_load(self.id, operation.id);
        self.code_operations.on_load.push(operation);
    }

    fn queue_ready_on_load_operations(&mut self) {
        let mut queue = self
            .env
            .code_operations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for operation in &mut self.code_operations.on_load {
            if operation
                .reply
                .as_ref()
                .is_some_and(|reply| reply.is_closed())
                || queue.is_cancelled(self.id, operation.id)
            {
                // Like an active hook, a parked hook keeps its exact candidate
                // and continuation until the original coordinator terminal.
                operation.reply.take();
            }
            if matches!(
                operation.phase,
                ActivePhase::AwaitingOnLoadCoordinator {
                    terminal: Some(_),
                    ..
                }
            ) {
                queue.queue_on_load_resume(self.id, operation.id);
            }
        }
    }

    fn advance_awaiting_on_load_coordinator(&mut self) {
        // Admission does not remove operations, so index the retained owners
        // directly instead of allocating another list of operation identities.
        for index in 0..=self.code_operations.on_load.len() {
            let active = if index == 0 {
                self.code_operations.active.as_ref()
            } else {
                self.code_operations.on_load.get(index - 1)
            };
            let Some((operation, module)) = active.and_then(|active| match &active.phase {
                ActivePhase::AwaitingOnLoadCoordinator {
                    runner: None,
                    module,
                    ..
                } => Some((active.id, module.clone())),
                _ => None,
            }) else {
                continue;
            };
            let Ok(runner) = self.try_spawn_on_load_coordinator(
                module,
                crate::task::OnLoadCoordinatorDestination::CodeService { operation },
            ) else {
                // Capacity refusal keeps this exact staged operation parked;
                // unrelated code work still uses the original queue lane.
                continue;
            };
            let active = self
                .code_operations
                .operation_mut(operation)
                .expect("coordinator admission retains its original operation");
            let ActivePhase::AwaitingOnLoadCoordinator { runner: slot, .. } = &mut active.phase
            else {
                unreachable!("coordinator admission cannot overtake its operation")
            };
            *slot = Some(runner);
        }
    }

    pub(super) fn finish_on_load_coordinator(
        &mut self,
        destination: crate::task::OnLoadCoordinatorDestination,
        terminal_module: Atom,
        phase: dreamvm_interp::OnLoadCoordinatorPhase,
    ) {
        let operation = match destination {
            crate::task::OnLoadCoordinatorDestination::CodeService { operation } => operation,
            crate::task::OnLoadCoordinatorDestination::Autoload { .. } => {
                unreachable!("autoload coordinator terminal has its own typed destination")
            }
        };
        if phase == dreamvm_interp::OnLoadCoordinatorPhase::CallingHook {
            return;
        }
        if let Some(parked) = self
            .code_operations
            .on_load
            .iter_mut()
            .find(|parked| parked.id == operation)
        {
            if let ActivePhase::AwaitingOnLoadCoordinator {
                module, terminal, ..
            } = &mut parked.phase
                && *module == terminal_module
            {
                *terminal = Some(phase);
            }
            return;
        }
        let Some(active) = self.code_operations.active.as_ref() else {
            return;
        };
        if active.id != operation {
            return;
        }
        let ActivePhase::AwaitingOnLoadCoordinator {
            runner: Some(_),
            module,
            continuation: _,
            reductions: _,
            ..
        } = &active.phase
        else {
            return;
        };
        if *module != terminal_module {
            return;
        }
        if phase == dreamvm_interp::OnLoadCoordinatorPhase::PublishReady
            && active.permission.is_none()
        {
            let active = self
                .code_operations
                .active
                .as_mut()
                .expect("validated operation");
            let retained = std::mem::replace(&mut active.phase, ActivePhase::Preparing);
            let ActivePhase::AwaitingOnLoadCoordinator {
                candidate,
                runner,
                module,
                continuation,
                reductions,
                terminal: _,
            } = retained
            else {
                unreachable!("validated on-load coordinator")
            };
            let Some(PendingActivation::OnLoadTerminal {
                candidate,
                runner,
                module,
                continuation,
                reductions,
                phase,
            }) = self.admit_code_publication(PendingActivation::OnLoadTerminal {
                candidate,
                runner,
                module,
                continuation,
                reductions,
                phase,
            })
            else {
                return;
            };
            self.code_operations
                .active
                .as_mut()
                .expect("admitted operation")
                .phase = ActivePhase::AwaitingOnLoadCoordinator {
                terminal: None,
                candidate,
                runner,
                module: module.clone(),
                continuation,
                reductions,
            };
            self.finish_on_load_coordinator(
                crate::task::OnLoadCoordinatorDestination::CodeService { operation },
                module,
                phase,
            );
            return;
        }
        let mut active = self
            .code_operations
            .active
            .take()
            .expect("validated coordinator operation remains active");
        let active_phase = std::mem::replace(&mut active.phase, ActivePhase::Preparing);
        let ActivePhase::AwaitingOnLoadCoordinator {
            candidate,
            runner: _,
            module,
            continuation,
            reductions,
            terminal: _,
        } = active_phase
        else {
            unreachable!("coordinator phase was validated before publication")
        };
        let publication = if phase == dreamvm_interp::OnLoadCoordinatorPhase::PublishReady {
            let token = Arc::try_unwrap(candidate).unwrap_or_else(|_| {
                panic!("a terminal coordinator has retired its original candidate loan")
            });
            // Keep the operation's observation identity visible through all
            // publication locks, then take it again for terminal completion.
            self.code_operations.active = Some(active);
            let outcome =
                self.publish_on_load_candidate(self.active_code_permission(), module, Some(token));
            active = self
                .code_operations
                .active
                .take()
                .expect("publication retains its exact active operation");
            Some(outcome)
        } else {
            None
        };
        if let Some(permission) = active.permission.take()
            && let Err(incident) = permission.release()
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
        match continuation {
            OnLoadContinuation::BootMany { module, state } => {
                match publication {
                    Some(Ok(result)) if code_value_is_true(&result) => {
                        active.boot_position = None;
                        active.boot_batch_positions.clear();
                        // Hooks may load or delete later modules, or change
                        // the code path. Refresh the remaining authored tail
                        // on the ordinary off-thread preparation owner.
                        active.boot_reductions = state.reductions;
                        let operation = CodeServiceOperation::BootEnsureModulesLoaded {
                            modules: state
                                .remaining
                                .into_iter()
                                .map(|(module, _)| module)
                                .collect(),
                            origin: active
                                .boot_origin
                                .as_ref()
                                .expect("retained boot origin")
                                .retain(),
                        };
                        let id = active.id;
                        self.code_operations.active = Some(active);
                        self.submit_code_operation(id, operation);
                    }
                    Some(Err(error)) => self
                        .complete_taken_code_operation(active, code_reply(Err(error), reductions)),
                    _ => self.complete_taken_code_operation(
                        active,
                        code_reply(
                            Ok(error_list(vec![(module, "on_load_failure")])),
                            reductions,
                        ),
                    ),
                }
            }

            OnLoadContinuation::Single { success, failure } => {
                let outcome = match publication {
                    Some(Ok(result)) if code_value_is_true(&result) => Ok(success),
                    Some(other) => other,
                    None => Ok(failure),
                };
                self.complete_taken_code_operation(active, code_reply(outcome, reductions));
            }
            OnLoadContinuation::EnsureMany {
                module,
                remaining,
                mut errors,
            } => {
                match publication {
                    Some(Ok(result)) if code_value_is_true(&result) => {}
                    Some(Ok(result)) => {
                        self.complete_taken_code_operation(
                            active,
                            code_reply(Ok(result), reductions),
                        );
                        return;
                    }
                    Some(Err(_)) => errors.push((module, "badfile")),
                    None => errors.push((module, "on_load_failure")),
                }
                self.code_operations.active = Some(active);
                self.continue_ensure_hooks(remaining, errors, reductions);
            }
        }
    }

    pub(crate) fn has_runnable_on_load_terminal_effect(&self) -> bool {
        let current_epoch = self.kernel.state().process_capacity_epoch();
        self.on_load_terminal_effects.iter().any(|effect| {
            effect
                .retry_after_capacity_epoch
                .is_none_or(|blocked_epoch| blocked_epoch != current_epoch)
        })
    }

    pub(crate) fn has_pending_on_load_terminal_effect(&self) -> bool {
        !self.on_load_terminal_effects.is_empty()
    }

    /// Settle the next capacity-ready hidden coordinator terminal.
    ///
    /// Terminal effects are detached before their resident closes. Recovery
    /// admission may retain the exact root-free effect until a later process
    /// capacity epoch, so the ordinary scheduler loop must drive this queue
    /// even when no BEAM resident is runnable.
    pub(crate) fn drive_runnable_on_load_terminal_effect(&mut self) {
        let attempts = self.on_load_terminal_effects.len();
        for _ in 0..attempts {
            let Some(mut effect) = self.on_load_terminal_effects.pop_front() else {
                break;
            };
            if effect
                .retry_after_capacity_epoch
                .is_some_and(|blocked_epoch| {
                    blocked_epoch == self.kernel.state().process_capacity_epoch()
                })
            {
                self.on_load_terminal_effects.push_back(effect);
                continue;
            }
            effect.retry_after_capacity_epoch = None;
            self.settle_on_load_terminal_effect(effect);
        }
    }

    pub(crate) fn settle_on_load_terminal_effect(
        &mut self,
        mut effect: crate::task::OnLoadCoordinatorTerminalEffect,
    ) {
        use crate::task::OnLoadCoordinatorTerminalAction;

        match effect.action() {
            OnLoadCoordinatorTerminalAction::Settle => {
                self.settle_on_load_destination(effect.destination, effect.module, effect.phase);
            }
            OnLoadCoordinatorTerminalAction::MarkFailedThenRecover => {
                code_server_lock!(
                    self.env.code_server,
                    self.env.code_service_observation,
                    self.active_code_service_observation_kind()
                )
                .mark_pending_on_load_failed(&effect.module)
                .expect("a hook-terminal coordinator retains its exact pending candidate");
                effect.phase = dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed;
                self.admit_on_load_recovery(effect);
            }
            OnLoadCoordinatorTerminalAction::RecoverFailedPurge => {
                self.admit_on_load_recovery(effect);
            }
        }
    }

    fn settle_on_load_destination(
        &mut self,
        destination: crate::task::OnLoadCoordinatorDestination,
        module: Atom,
        phase: dreamvm_interp::OnLoadCoordinatorPhase,
    ) {
        match destination {
            destination @ crate::task::OnLoadCoordinatorDestination::CodeService { .. } => {
                self.finish_on_load_coordinator(destination, module, phase);
            }
            crate::task::OnLoadCoordinatorDestination::Autoload {
                module: destination_module,
                intent,
            } => {
                assert_eq!(
                    destination_module, module,
                    "an autoload terminal retains its exact module destination"
                );
                self.finish_autoload_coordinator(destination_module, intent, phase);
            }
        }
    }

    fn admit_on_load_recovery(&mut self, mut effect: crate::task::OnLoadCoordinatorTerminalEffect) {
        effect.retry_after_capacity_epoch = None;
        match self.try_spawn_failed_on_load_coordinator(effect.module.clone(), effect.destination) {
            Ok(_) => {}
            Err((DirectSpawnError::SystemLimit, destination)) => {
                effect.destination = destination;
                effect.retry_after_capacity_epoch =
                    Some(self.kernel.state().process_capacity_epoch());
                self.on_load_terminal_effects.push_front(effect);
            }
            Err((error, _destination)) => {
                panic!("the fixed on-load recovery entry must remain executable: {error}")
            }
        }
    }

    fn cancel_code_operation_if_needed(&mut self) {
        let Some(active) = self.code_operations.active.as_ref() else {
            return;
        };
        if active.load_binary_purge.as_ref().is_some_and(|control| {
            control.decision() == dreamvm_interp::LoadBinaryPurgeDecision::Continue
        }) {
            // Hard purge is already terminal. Like OTP's independent
            // code_server, finish publication even if the requester exits.
            return;
        }
        if matches!(active.phase, ActivePhase::AwaitingLoadBinaryPurge { .. }) {
            // The client Drop transition either aborts a purge this process
            // still owns or marks an existing-purge wait dead. The service
            // owner then wakes and maps completion to publication or abort to
            // `not_purged`.
            return;
        }
        let cancelled = active.reply.as_ref().is_none_or(|reply| reply.is_closed())
            || self
                .env
                .code_operations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_cancelled(self.id, active.id);
        if !cancelled {
            return;
        }

        if matches!(active.phase, ActivePhase::PreparingFinishLoading) {
            // The worker can own a claim. Its completion must retire that
            // claim before cancellation releases the VM loading lane.
            return;
        }
        if matches!(
            &active.phase,
            ActivePhase::AwaitingOnLoadCoordinator { .. }
                | ActivePhase::AwaitingModuleActivation {
                    pending: PendingActivation::OnLoadTerminal { .. },
                    ..
                }
        ) {
            // The caller's reply closes independently. The original candidate
            // reaches its coordinator terminal even if publication must wait
            // for mutation admission after the hook has returned.
            self.code_operations
                .active
                .as_mut()
                .expect("checked active on-load operation")
                .reply
                .take();
            return;
        }
        let mut active = self
            .code_operations
            .active
            .take()
            .expect("active operation");
        drop(std::mem::replace(&mut active.phase, ActivePhase::Preparing));
        #[cfg(feature = "test-observability")]
        let (observation, apply_timer) = (active.observation, active.apply_timer);
        self.env
            .code_operations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .complete(self.id, active.id);
        #[cfg(feature = "test-observability")]
        self.env.code_service_observation.record_terminal(
            observation,
            CodeServiceTerminal::CancelledActive,
            apply_timer,
        );
    }

    fn finish_code_operation(&mut self, reply: CodeServiceReply) {
        let active = self
            .code_operations
            .active
            .take()
            .expect("active code operation");
        self.complete_taken_code_operation(active, reply);
    }

    fn complete_taken_code_operation(
        &mut self,
        mut active: ActiveOperation,
        reply: CodeServiceReply,
    ) {
        drop(std::mem::replace(&mut active.phase, ActivePhase::Preparing));
        #[cfg(feature = "test-observability")]
        let (observation, apply_timer) = (active.observation, active.apply_timer);
        self.env
            .code_operations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .complete(self.id, active.id);
        let ActiveOperation {
            reply: initial_reply,
            load_binary_purge,
            origin_notify,
            ..
        } = active;
        #[cfg(feature = "test-observability")]
        {
            let delivered = if let Some(initial_reply) = initial_reply {
                initial_reply.send(reply).is_ok()
            } else if let Some(control) = load_binary_purge {
                control.complete(reply.completion, reply.reductions);
                true
            } else {
                false
            };
            self.env.code_service_observation.record_terminal(
                observation,
                if delivered {
                    CodeServiceTerminal::Reply
                } else {
                    CodeServiceTerminal::ReplyDropped
                },
                apply_timer,
            );
        }
        #[cfg(not(feature = "test-observability"))]
        if let Some(initial_reply) = initial_reply {
            let _ = initial_reply.send(reply);
        } else if let Some(control) = load_binary_purge {
            control.complete(reply.completion, reply.reductions);
        }
        origin_notify.notify_one();
    }

    fn finish_code_operation_without_reply(&mut self) {
        let mut active = self
            .code_operations
            .active
            .take()
            .expect("active code operation");
        drop(std::mem::replace(&mut active.phase, ActivePhase::Preparing));
        #[cfg(feature = "test-observability")]
        let (observation, apply_timer) = (active.observation, active.apply_timer);
        self.env
            .code_operations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .complete(self.id, active.id);
        #[cfg(feature = "test-observability")]
        self.env.code_service_observation.record_terminal(
            observation,
            CodeServiceTerminal::CancelledActive,
            apply_timer,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::sync::atomic::AtomicBool;
    use std::task::Poll;

    use super::*;

    fn prewarm_temp_dir(label: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "dreamvm-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn prewarm_archive(entries: &[(&str, &[u8])]) -> dreamvm_code_server::EmbeddedArchive {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            writer
                .start_file(*name, zip::write::FileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        dreamvm_code_server::EmbeddedArchive::from_zip_bytes(
            writer.finish().unwrap().into_inner(),
            "/__dream_prewarm__",
        )
    }

    fn prewarm_candidate(name: &str) -> PreparedCandidate {
        let module = Atom::from_utf8(name.as_bytes()).unwrap();
        let bytes = dreamvm_test_fixtures::fixture_bytes(name);
        prepare_candidate(
            module,
            LoadedFilename::Path(format!("{name}.beam").into()),
            bytes,
            &dreamvm_atom_table::AtomTable::default(),
            &dreamvm_bif_erlang::BifTable::new(),
        )
        .unwrap()
    }

    #[test]
    fn prewarm_boot_path_selects_elixir_only_before_kernel() {
        for (dirs, expected) in [
            (
                vec![
                    "/opt/elixir/lib/elixir/ebin",
                    "/opt/otp/lib/kernel-10.2/ebin",
                ],
                true,
            ),
            (
                vec![
                    "/opt/otp/lib/kernel-10.2/ebin",
                    "/opt/elixir/lib/elixir/ebin",
                ],
                false,
            ),
            (
                vec![
                    ".",
                    "/opt/elixir/lib/elixir-1.19/ebin/",
                    "/opt/otp/lib/kernel/ebin",
                ],
                true,
            ),
            (
                vec![
                    "/opt/otp/lib/kernel/ebin",
                    "/opt/elixir/lib/elixir-1.19/ebin",
                ],
                false,
            ),
            (vec!["/opt/elixir/lib/elixir", "/opt/demo/ebin"], false),
            (
                vec!["/opt/elixir/lib/elixir_ls/ebin", "/opt/otp/lib/kernel/ebin"],
                false,
            ),
            (vec![], false),
        ] {
            let path = CodePath::from_dirs(dirs.iter().map(PathBuf::from));
            assert_eq!(
                PreparedModuleCache::code_path_leads_with_elixir(&path),
                expected,
                "{dirs:?}"
            );
        }
    }

    #[test]
    fn prewarm_boot_path_queues_once_and_shares_elixir_trigger_guard() {
        let names: Vec<_> = ELIXIR_STARTUP_PREWARM_COHORT
            .iter()
            .map(|name| format!("lib/elixir/ebin/{name}.beam"))
            .collect();
        let entries: Vec<_> = names
            .iter()
            .map(|name| (name.as_str(), b"unused".as_slice()))
            .collect();
        let archive = prewarm_archive(&entries);
        let elixir = PathBuf::from(archive.root()).join("lib/elixir/ebin");
        let kernel = PathBuf::from("/opt/otp/lib/kernel-10.2/ebin");
        let mut path = CodePath::from_dirs([kernel.clone(), elixir.clone()]);
        path.add_embedded_archive(archive);
        let cache = Arc::new(PreparedModuleCache::default());
        let bifs = Arc::new(dreamvm_bif_erlang::BifTable::new());
        cache.maybe_prewarm_for_boot_path(&path, &bifs);
        cache.assert_no_prewarm_for_test();
        // Retain jobs for deterministic inspection instead of starting workers.
        cache.state.lock().unwrap().workers = PREWARM_WORKERS;
        path.set_path(vec![elixir, kernel]);
        cache.maybe_prewarm_for_boot_path(&path, &bifs);
        cache.maybe_prewarm_for_boot_path(&path, &bifs);
        cache.maybe_prewarm_for_trigger(&path, &Atom::from_utf8(b"elixir").unwrap(), &bifs);
        let mut state = cache.state.lock().unwrap();
        assert_eq!(state.candidates, ELIXIR_STARTUP_PREWARM_COHORT.len());
        assert_eq!(
            state
                .pending
                .iter()
                .map(|job| job.module.as_str())
                .collect::<Vec<_>>(),
            ELIXIR_STARTUP_PREWARM_COHORT
        );
        assert!(cache.elixir_prewarmed.load(Ordering::Acquire));
        state.workers = 0;
    }

    #[test]
    fn prewarm_passive_lookup_and_non_elixir_trigger_leave_cache_empty() {
        let archive = prewarm_archive(&[("lib/demo/ebin/factorial.beam", b"unused")]);
        let mut path = CodePath::from_dirs([PathBuf::from(archive.root()).join("lib/demo/ebin")]);
        path.add_embedded_archive(archive);
        let cache = Arc::new(PreparedModuleCache::default());
        let module = Atom::from_utf8(b"factorial").unwrap();
        let bifs = Arc::new(dreamvm_bif_erlang::BifTable::new());
        cache.maybe_prewarm_for_trigger(&path, &module, &bifs);
        // Holding the mutex proves empty-cache probes do not take it.
        {
            let _state = cache.state.lock().unwrap();
            assert!(cache.lookup_slot(&path, &module).is_none());
            assert!(cache.ready_embedded(&path, &module).is_none());
        }
        cache.assert_no_prewarm_for_test();
    }

    #[test]
    fn prewarm_elixir_trigger_queues_only_startup_cohort_in_order_once() {
        let names: Vec<_> = ELIXIR_STARTUP_PREWARM_COHORT
            .iter()
            .chain(["elixir", "dets", "qlc"].iter())
            .map(|name| format!("lib/demo/ebin/{name}.beam"))
            .collect();
        let entries: Vec<_> = names
            .iter()
            .map(|name| (name.as_str(), b"unused".as_slice()))
            .collect();
        let archive = prewarm_archive(&entries);
        let mut path = CodePath::from_dirs([
            PathBuf::from("."),
            PathBuf::from(archive.root()).join("lib/demo/ebin"),
        ]);
        path.add_embedded_archive(archive);
        let cache = Arc::new(PreparedModuleCache::default());
        // Keep the queue visible without racing real preparation workers.
        cache.state.lock().unwrap().workers = PREWARM_WORKERS;
        let trigger = Atom::from_utf8(b"elixir").unwrap();
        let bifs = Arc::new(dreamvm_bif_erlang::BifTable::new());
        cache.maybe_prewarm_for_trigger(&path, &trigger, &bifs);
        // A new selected archive must not trigger a second startup cohort.
        path.add_embedded_archive(prewarm_archive(&entries));
        cache.maybe_prewarm_for_trigger(&path, &trigger, &bifs);
        let mut state = cache.state.lock().unwrap();
        assert_eq!(state.candidates, ELIXIR_STARTUP_PREWARM_COHORT.len());
        assert_eq!(
            state
                .pending
                .iter()
                .map(|job| job.module.as_str())
                .collect::<Vec<_>>(),
            ELIXIR_STARTUP_PREWARM_COHORT
        );
        state.workers = 0;
        drop(state);
        assert!(cache.lookup_slot(&path, &trigger).is_none());
        let unused = Atom::from_utf8(b"dets").unwrap();
        assert!(cache.lookup_slot(&path, &unused).is_none());
    }

    #[test]
    fn prewarm_embedded_reuses_portable_ir_without_atom_admission_or_publication() {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let archive = prewarm_archive(&[("lib/demo/ebin/factorial.beam", bytes)]);
        let dir = PathBuf::from(archive.root()).join("lib/demo/ebin");
        let mut path = CodePath::from_dirs([PathBuf::from("."), dir.clone()]);
        path.add_embedded_archive(archive.clone());
        let cache = Arc::new(PreparedModuleCache::default());
        let atoms = dreamvm_atom_table::AtomTable::default();
        let before = atoms.len();
        let bifs = Arc::new(dreamvm_bif_erlang::BifTable::new());
        let module = Atom::from_utf8(b"factorial").unwrap();
        cache.prewarm_modules(&path, &["factorial"], &bifs);
        let slot = cache.lookup_slot(&path, &module).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while slot.ready().is_none() {
            cache.prewarm_modules(&path, &["factorial"], &bifs);
            assert!(
                std::time::Instant::now() < deadline,
                "explicit member prepares"
            );
            std::thread::yield_now();
        }
        let first = resolved_candidate_with_slot(module.clone(), &path, &bifs, Some(slot)).unwrap();
        let hit = cache.ready_embedded(&path, &module).unwrap();
        assert!(Arc::ptr_eq(&first.candidate, &hit.candidate));
        assert!(
            matches!(&hit.source, LoadedFilename::Path(path) if path == &dir.join("factorial.beam"))
        );
        assert_eq!(atoms.len(), before);
        let server = CodeServer::new(dreamvm_term::VmIdentityDomain::new(), Arc::new(atoms));
        assert!(!server.is_loaded(&module));
        let autoload = hit.into_autoload();
        assert!(Arc::ptr_eq(&first.candidate, &autoload.candidate));

        let host = prewarm_temp_dir("prewarm-shadow");
        std::fs::create_dir_all(&host).unwrap();
        std::fs::write(host.join("factorial.beam"), b"broken shadow").unwrap();
        path.add_patha(&host);
        assert!(cache.ready_embedded(&path, &module).is_none());
        assert!(matches!(
            resolved_candidate_with_slot(
                module.clone(),
                &path,
                &bifs,
                cache.lookup_slot(&path, &module)
            ),
            Err("badfile")
        ));
        std::fs::remove_dir_all(&host).unwrap();
        path.del_path(host.to_str().unwrap());
        path.add_embedded_archive(prewarm_archive(&[(
            "lib/demo/ebin/factorial.beam",
            b"broken replacement",
        )]));
        assert!(cache.ready_embedded(&path, &module).is_none());
    }

    #[test]
    fn prewarm_runtime_filesystem_directory_reuses_ir_and_rejects_replacement() {
        let scratch = prewarm_temp_dir("prewarm-runtime-files");
        let dir = scratch.join("lib/demo/ebin");
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["factorial", "compressed_loader"] {
            std::fs::write(
                dir.join(format!("{name}.beam")),
                dreamvm_test_fixtures::fixture_bytes(name),
            )
            .unwrap();
        }
        let path = CodePath::from_dirs([dir.clone()]);
        let cache = Arc::new(PreparedModuleCache::default());
        let bifs = Arc::new(dreamvm_bif_erlang::BifTable::new());
        let module = Atom::from_utf8(b"factorial").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let (slot, ready) = loop {
            cache.prewarm_modules(&path, &["factorial", "compressed_loader"], &bifs);
            let slot = cache.lookup_slot(&path, &module).unwrap();
            if let Some(ready) = slot.ready() {
                break (slot, ready);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "filesystem member prepares"
            );
            std::thread::yield_now();
        };
        let hit =
            resolved_candidate_with_slot(module.clone(), &path, &bifs, Some(Arc::clone(&slot)))
                .unwrap();
        assert!(Arc::ptr_eq(&ready.candidate, &hit.candidate));
        std::fs::write(dir.join("factorial.beam"), b"replacement").unwrap();
        assert!(matches!(
            resolved_candidate_with_slot(module.clone(), &path, &bifs, Some(Arc::clone(&slot))),
            Err("badfile")
        ));
        std::fs::remove_file(dir.join("factorial.beam")).unwrap();
        assert!(matches!(
            resolved_candidate_with_slot(module, &path, &bifs, Some(slot)),
            Err("nofile")
        ));
        std::fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn prewarm_file_hit_rechecks_bytes_even_with_preserved_size_and_mtime() {
        let dir = prewarm_temp_dir("prewarm-file");
        std::fs::create_dir_all(&dir).unwrap();
        let filename = dir.join("factorial.beam");
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial").to_vec();
        std::fs::write(&filename, &bytes).unwrap();
        let metadata = std::fs::metadata(&filename).unwrap();
        let modified = metadata.modified().unwrap();
        let mut candidate = prewarm_candidate("factorial");
        candidate.source = LoadedFilename::Path(filename.clone());
        let slot = PreparedModuleSlot {
            source: PreparedDirectorySource {
                archive: None,
                dir: dir.clone(),
            },
            filename: filename.clone(),
            ready: OnceLock::from((
                candidate,
                Some(PreparedFileSnapshot {
                    len: metadata.len(),
                    modified,
                    bytes: bytes.clone(),
                }),
            )),
        };
        assert!(slot.ready().is_some());
        let mut changed = bytes;
        changed[0] ^= 1;
        std::fs::write(&filename, changed).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&filename)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert_eq!(
            std::fs::metadata(&filename).unwrap().modified().unwrap(),
            modified
        );
        assert!(slot.ready().is_none());
        std::fs::remove_file(&filename).unwrap();
        assert!(slot.ready().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prewarm_bounds_directory_admission_and_cancels_with_queue() {
        let names: Vec<_> = (0..PREWARM_DIRECTORY_LIMIT + 20)
            .map(|index| format!("lib/demo/ebin/member_{index}.beam"))
            .collect();
        let entries: Vec<_> = names
            .iter()
            .map(|name| (name.as_str(), b"bad beam".as_slice()))
            .collect();
        let archive = prewarm_archive(&entries);
        let mut path = CodePath::from_dirs([PathBuf::from(archive.root()).join("lib/demo/ebin")]);
        path.add_embedded_archive(archive);
        let queue = CodeOperationQueue::default();
        let cache = Arc::clone(&queue.prepared);
        let module = Atom::from_utf8(b"member_0").unwrap();
        let bifs = Arc::new(dreamvm_bif_erlang::BifTable::new());
        let members: Vec<_> = (0..PREWARM_DIRECTORY_LIMIT + 20)
            .map(|index| format!("member_{index}"))
            .collect();
        let members: Vec<_> = members.iter().map(String::as_str).collect();
        cache.prewarm_modules(&path, &members, &bifs);
        assert!(cache.lookup_slot(&path, &module).is_some());
        {
            let state = cache.state.lock().unwrap();
            assert_eq!(state.candidates, PREWARM_DIRECTORY_LIMIT);
            assert!(state.workers <= PREWARM_WORKERS);
        }
        drop(queue);
        assert!(cache.cancelled.load(Ordering::Acquire));
        {
            let _state = cache.state.lock().unwrap();
            assert!(cache.lookup_slot(&path, &module).is_none());
            assert!(cache.ready_embedded(&path, &module).is_none());
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while cache.state.lock().unwrap().workers != 0 && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(cache.state.lock().unwrap().workers, 0);
    }

    #[test]
    fn prewarm_bounds_total_admission_across_directories() {
        let names: Vec<_> = (0..PREWARM_CANDIDATE_LIMIT + PREWARM_DIRECTORY_LIMIT)
            .map(|index| format!("member_{index}"))
            .collect();
        let filenames: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                format!(
                    "lib/demo_{}/ebin/{name}.beam",
                    index / PREWARM_DIRECTORY_LIMIT
                )
            })
            .collect();
        let entries: Vec<_> = filenames
            .iter()
            .map(|name| (name.as_str(), b"unused".as_slice()))
            .collect();
        let archive = prewarm_archive(&entries);
        let mut path = CodePath::from_dirs(
            (0..=PREWARM_CANDIDATE_LIMIT / PREWARM_DIRECTORY_LIMIT)
                .map(|index| PathBuf::from(archive.root()).join(format!("lib/demo_{index}/ebin"))),
        );
        path.add_embedded_archive(archive);
        let cache = Arc::new(PreparedModuleCache::default());
        cache.state.lock().unwrap().workers = PREWARM_WORKERS;
        let bifs = Arc::new(dreamvm_bif_erlang::BifTable::new());
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        cache.prewarm_modules(&path, &names, &bifs);
        let mut state = cache.state.lock().unwrap();
        assert_eq!(state.candidates, PREWARM_CANDIDATE_LIMIT);
        assert_eq!(state.pending.len(), PREWARM_CANDIDATE_LIMIT);
        assert!(
            state
                .directories
                .iter()
                .all(|directory| directory.entries.len() <= PREWARM_DIRECTORY_LIMIT)
        );
        state.workers = 0;
    }

    #[derive(Default)]
    struct SelectedCodeDestination {
        returns: usize,
        raises: usize,
    }

    impl dreamvm_error::ResumeDestination for SelectedCodeDestination {
        fn install_return_term(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), dreamvm_error::ResumeFailure> {
            self.returns += 1;
            Ok(())
        }

        fn install_raise_term(
            &mut self,
            _class: Class,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), dreamvm_error::ResumeFailure> {
            self.raises += 1;
            Ok(())
        }

        fn install_raise_owned_exception(
            &mut self,
            _exception: dreamvm_error::OwnedException,
        ) -> Result<(), dreamvm_error::ResumeFailure> {
            unreachable!("code-service failures build at the destination")
        }
    }

    fn settle_selected_code_completion(
        outcome: CodeServiceOutcome,
        destination: &mut SelectedCodeDestination,
    ) {
        let returns = outcome.is_ok();
        let TrapCompletion::Resume(recipe) = selected_code_completion(outcome);
        let mut context = dreamvm_error::ResumeContext::new(destination);
        let disposition = recipe
            .resume(&mut context)
            .expect("selected code-service DTO builds at its destination");
        assert_eq!(disposition.returned(), returns);
        assert_eq!(disposition.raised(), !returns);
        assert_eq!(
            context.into_terminal(),
            if returns {
                dreamvm_error::ResumeContextTerminal::Returned
            } else {
                dreamvm_error::ResumeContextTerminal::Raised
            }
        );
    }

    #[test]
    fn parallel_preparation_preserves_index_order_and_singleton_thread() {
        let caller = std::thread::current().id();
        assert_eq!(
            parallel_map_indexed(vec![7], |index, item| {
                assert_eq!(std::thread::current().id(), caller);
                (index, item)
            }),
            vec![(0, 7)]
        );
        let visits = std::sync::atomic::AtomicUsize::new(0);
        let results = parallel_map_indexed((0..128).collect(), |index, item| {
            if index % 3 == 0 {
                std::thread::yield_now();
            }
            visits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (index, item * item)
        });
        assert_eq!(
            results,
            (0..128)
                .map(|index| (index, index * index))
                .collect::<Vec<_>>()
        );
        assert_eq!(visits.load(std::sync::atomic::Ordering::Relaxed), 128);
    }

    #[test]
    fn selected_code_reply_dtos_build_every_result_family_and_raise() {
        let module = Atom::known("selected_code_module");
        let values = vec![
            atom("ok"),
            charlist("beam/path"),
            module_success(module.clone()),
            all_available_value(vec![(
                "selected_code_module".to_owned(),
                LoadedFilename::Path("beam/path".into()),
                true,
            )]),
            module_statuses_value(vec![(module.clone(), code_atom("loaded"))]),
            atom_list_value(vec![module.clone()]),
            release_install_check_value(false, "1.2"),
            error_list(vec![(module.clone(), "badfile")]),
            module_exception("not_purged", [module.clone()]),
            CodeServiceValue::NativeImports(vec![NativeImportMfa {
                module: Atom::known("erlang"),
                function: Atom::known("length"),
                arity: 1,
            }]),
        ];
        let mut destination = SelectedCodeDestination::default();
        for value in values {
            settle_selected_code_completion(Ok(value), &mut destination);
        }
        settle_selected_code_completion(
            Err(code_service_exception("worker failed")),
            &mut destination,
        );
        assert_eq!(destination.returns, 10);
        assert_eq!(destination.raises, 1);
    }

    #[test]
    fn finish_loading_repeated_modules_match_otp_later_occurrences() {
        let first = Atom::from_utf8(b"first").expect("test atom");
        let second = Atom::from_utf8(b"second").expect("test atom");
        assert_eq!(
            repeated_modules([&first, &second, &first, &first, &second]),
            vec![first.clone(), first, second],
        );
    }

    #[test]
    fn finish_loading_checks_multi_on_load_before_duplicate_modules() {
        let source = include_str!("code_service.rs");
        let finish_loading = source
            .split_once("    fn install_finish_loading(")
            .expect("finish-loading route remains present")
            .1
            .split_once("    fn native_import_error_term(")
            .expect("native-import mapper follows finish-loading route")
            .0;
        assert!(
            finish_loading
                .find("candidate.info.on_load.is_some()")
                .expect("finish-loading checks on-load metadata")
                < finish_loading
                    .find("repeated_modules(")
                    .expect("finish-loading classifies duplicate modules"),
        );
    }

    #[test]
    fn live_batch_routes_use_activation_claim_staging() {
        let source = include_str!("code_service.rs");
        let production = source
            .split_once("\n#[cfg(test)]\nmod tests")
            .expect("code service keeps one test-module boundary")
            .0;
        let atomic = production
            .split_once("    fn install_atomic(")
            .expect("atomic route remains present")
            .1
            .split_once("    fn install_finish_loading(")
            .expect("finish-loading route follows atomic route")
            .0;
        let finish_loading = production
            .split_once("    fn install_finish_loading(")
            .expect("finish-loading route remains present")
            .1
            .split_once("    fn native_import_error_term(")
            .expect("native-import mapper follows finish-loading route")
            .0;

        assert_eq!(production.matches(".stage_modules_atomically(").count(), 1);
        assert_eq!(production.matches(".stage_activated_batch(").count(), 1);
        assert_eq!(atomic.matches(".activate_code_candidate_batch(").count(), 1);
        assert_eq!(
            finish_loading
                .matches(".activate_code_candidate_batch(")
                .count(),
            1,
        );
    }

    #[test]
    fn waiting_finish_validates_after_rejection_and_both_cancellation_phases() {
        fn take_finish(scheduler: &mut Scheduler) -> (OperationId, PreparedCodeOperation) {
            let queued = scheduler
                .env
                .code_operations
                .lock()
                .unwrap()
                .claim(scheduler.id, &scheduler.io.sched_inbox_notify)
                .expect("previous transaction has released the loading lane");
            let ClaimedCodeOperation::New(queued) = queued else {
                panic!("test submits a new finish-loading operation")
            };
            let id = queued.id;
            scheduler.code_operations.active = Some(ActiveOperation {
                id,
                reply: Some(queued.reply),
                load_binary_purge: queued.load_binary_purge,
                origin_notify: queued.origin_notify,
                boot_origin: None,
                boot_position: None,
                boot_batch_positions: Vec::new(),
                boot_reductions: 0,
                phase: ActivePhase::PreparingFinishLoading,
                permission: None,
                #[cfg(feature = "test-observability")]
                observation: queued.observation,
                #[cfg(feature = "test-observability")]
                apply_timer: None,
            });
            let CodeServiceOperation::FinishLoading { registry, handles } = queued.operation else {
                panic!("test submits prepared loading requests");
            };
            let prepared = prepare_finish_loading_handles(
                registry,
                handles,
                &scheduler.env.atom_table,
                &scheduler.env.bifs.bif_table,
            );
            assert!(
                matches!(&prepared, PreparedCodeOperation::Finish { .. }),
                "a waiting capability remains valid after restoration"
            );
            (id, prepared)
        }

        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let registry = Arc::clone(&scheduler.env.vm_registries.prepared_code);
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial").to_vec();
        let module = dreamvm_loader::parse_beam(&bytes).unwrap().name;
        let payload = registry
            .prepare_selected(
                scheduler.env.vm_registries.mint_magic_ref(),
                module,
                bytes,
                false,
            )
            .unwrap();
        let caller = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(1, 0)
            .unwrap();
        let submit = |handles| {
            scheduler.code_service.submit(
                caller.clone(),
                CodeServiceOperation::FinishLoading {
                    registry: Arc::clone(&registry),
                    handles,
                },
            )
        };
        let first = submit(vec![payload.clone(), payload.clone()]);
        let second = submit(vec![payload.clone()]);
        let third = submit(vec![payload.clone()]);
        let fourth = submit(vec![payload.clone()]);
        assert_eq!(registry.len(), 1, "waiting requests do not claim images");

        let (_, prepared) = take_finish(&mut scheduler);
        assert!(
            scheduler
                .env
                .code_operations
                .lock()
                .unwrap()
                .claim(scheduler.id, &scheduler.io.sched_inbox_notify)
                .is_none()
        );
        scheduler.apply_prepared_code_operation(prepared);
        assert_eq!(
            registry.len(),
            1,
            "duplicate rejection restores before lane release"
        );
        drop(first);

        let (_, prepared) = take_finish(&mut scheduler);
        let PreparedCodeOperation::Finish {
            candidates,
            claim,
            reductions,
        } = prepared
        else {
            unreachable!();
        };
        scheduler.await_module_activation(
            Box::pin(std::future::pending()),
            PendingActivation::Finish {
                candidates,
                claim,
                reductions,
            },
        );
        drop(second);
        scheduler.cancel_code_operation_if_needed();
        assert_eq!(
            registry.len(),
            1,
            "activation cancellation restores before lane release"
        );

        let (id, prepared) = take_finish(&mut scheduler);
        drop(third);
        scheduler.cancel_code_operation_if_needed();
        assert!(
            scheduler.code_operations.is_active(),
            "preparation cancellation retains the lane until the worker releases its claim"
        );
        assert!(
            scheduler
                .env
                .code_operations
                .lock()
                .unwrap()
                .claim(scheduler.id, &scheduler.io.sched_inbox_notify)
                .is_none()
        );
        scheduler.io.code_operation_tx.send(CodeOperationPrepared {
            id,
            result: Ok(prepared),
        });
        scheduler.drain_code_operation_preparations();
        assert_eq!(
            registry.len(),
            1,
            "cancelled worker result restores before lane release"
        );
        assert!(!scheduler.code_operations.is_active());

        let (_, prepared) = take_finish(&mut scheduler);
        drop(prepared);
        scheduler.finish_code_operation_without_reply();
        drop(fourth);
        drop(payload);
        assert!(registry.is_empty());
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn dropped_queued_receiver_reaches_one_terminal() {
        let observation = Arc::new(CodeServiceObservation::default());
        let queue = Arc::new(Mutex::new(CodeOperationQueue::new(Arc::clone(
            &observation,
        ))));
        let service = SchedulerCodeService::new(
            SchedulerId::FIRST,
            Arc::clone(&queue),
            Arc::new(AtomicBool::new(false)),
            Arc::new(tokio::sync::Notify::new()),
            Arc::clone(&observation),
        );
        let caller = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(1, 0)
            .expect("test caller");
        let operation = CodeServiceOperation::EnsureLoaded(
            Atom::from_utf8(b"queued_cancel").expect("test atom"),
        );
        let trap = service.submit(caller, operation);
        drop(trap);

        assert!(
            queue
                .lock()
                .unwrap()
                .claim(SchedulerId::FIRST, &Arc::new(tokio::sync::Notify::new()),)
                .is_none(),
            "a closed queued receiver is removed before claim"
        );
        let snapshot = observation.wait_for_workers_and_take();
        let row = snapshot.operation(
            dreamvm_interp::code_service_observation::CodeServiceOperationKind::EnsureLoaded,
        );
        assert_eq!(row.submissions(), 1);
        assert_eq!(row.terminal(CodeServiceTerminal::CancelledQueued), 1);
        assert!(snapshot.terminals_conserve());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn code_reply_traps_do_not_exhaust_tokio_cooperative_budget() {
        #[cfg(feature = "test-observability")]
        let observation = Arc::new(CodeServiceObservation::default());
        let queue = Arc::new(Mutex::new(CodeOperationQueue::new(
            #[cfg(feature = "test-observability")]
            Arc::clone(&observation),
        )));
        let service = SchedulerCodeService::new(
            SchedulerId::FIRST,
            Arc::clone(&queue),
            Arc::new(AtomicBool::new(false)),
            Arc::new(tokio::sync::Notify::new()),
            #[cfg(feature = "test-observability")]
            observation,
        );
        let caller = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(1, 0)
            .expect("test caller");

        // Keep all 129 receives inside one poll of the surrounding Tokio task.
        // Tokio grants 128 cooperative operations per task poll, so using
        // `oneshot::Receiver::poll` here strands the final ready reply even
        // though its sender succeeded.
        std::future::poll_fn(move |cx| {
            for operation in 1..=129 {
                let mut trap = service.submit(caller.clone(), CodeServiceOperation::AllAvailable);
                let queued = queue
                    .lock()
                    .unwrap()
                    .waiting
                    .pop_front()
                    .expect("submitted operation is queued");
                let QueuedCodeOperation::New(queued) = queued else {
                    panic!("submitted query is a new operation")
                };
                assert!(
                    queued.reply.send(code_reply(Ok(atom("ok")), 0)).is_ok(),
                    "trap receiver remains live"
                );

                match Future::poll(trap.as_mut(), cx) {
                    Poll::Ready(TrapCompletion::Resume(_)) => {}
                    Poll::Pending => {
                        panic!("ready operation {operation} was throttled by Tokio coop")
                    }
                }
            }
            Poll::Ready(())
        })
        .await;
    }
}
