//! Scheduler-owned execution for explicit `code:*` operations.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use dreamvm_code_server::{
    CodePath, CodeServer, LoadedFilename, StageModuleError, StagedModuleToken,
};
use dreamvm_error::{Exception, OffHeapException};
#[cfg(feature = "test-observability")]
use dreamvm_interp::code_service_observation::{
    CodeServiceObservation, CodeServiceObservationTicket, CodeServiceTerminal,
};
use dreamvm_interp::{
    AtomicLoadInput, CodeService, CodeServiceOperation, ModuleStatusRequest,
    RELEASE_INSTALL_CHECK_MARKER, RELEASE_INSTALL_CONTINUE, RELEASE_INSTALL_MISMATCH,
};
use dreamvm_ir::DreamModule;
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_process::TrapFuture;
use dreamvm_term::{OffHeapTerm, Pid as DreamPid, ReprView, Term};
use erly_symbols::Atom;

use crate::run_loop::helpers::SchedAtomLowerer;
use dreamvm_process::{ExitReason, SpawnOpts};

use crate::{EntryPoint, RunResult, Scheduler, SchedulerId};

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
    pub(crate) outcome: Result<OffHeapTerm, OffHeapException>,
    pub(crate) reductions: u32,
}

fn code_reply(outcome: Result<Term, Exception>, reductions: u32) -> CodeServiceReply {
    CodeServiceReply {
        outcome: outcome
            .map(|term| OffHeapTerm::detach(&term))
            .map_err(OffHeapException::detach),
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

/// One serialized explicit-code-operation lane per VM.
pub(crate) struct CodeOperationQueue {
    next_id: OperationId,
    waiting: VecDeque<QueuedOperation>,
    active: Option<ActiveClaim>,
    #[cfg(feature = "test-observability")]
    observation: Arc<CodeServiceObservation>,
}

impl CodeOperationQueue {
    pub(crate) fn new(
        #[cfg(feature = "test-observability")] observation: Arc<CodeServiceObservation>,
    ) -> Self {
        Self {
            next_id: 1,
            waiting: VecDeque::new(),
            active: None,
            #[cfg(feature = "test-observability")]
            observation,
        }
    }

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
        self.waiting.push_back(QueuedOperation {
            id,
            caller,
            origin,
            operation,
            load_binary_purge,
            reply,
            origin_notify,
            #[cfg(feature = "test-observability")]
            observation,
        });
    }

    /// Pull every read-only query this scheduler submitted, regardless of
    /// whether a mutating operation currently holds the lane.
    ///
    /// The lane exists to order code-server *mutations*. A load that is running
    /// its `on_load` hook still occupies the lane while executing arbitrary
    /// BEAM code, and that code may legitimately query the code path -- OTP's
    /// `crypto:on_load/0` reaches `code:where_is_file/1` through
    /// `application:load/1`. Holding those queries behind the load deadlocks:
    /// the load cannot finish until the hook returns, and the hook cannot
    /// return until the query is answered. Queries take no staging token and
    /// commit no generation, so they need no ordering against the load.
    fn claim_concurrent_queries(&mut self, owner: SchedulerId) -> Vec<QueuedOperation> {
        let mut claimed = Vec::new();
        let mut index = 0;
        while index < self.waiting.len() {
            let take = self.waiting[index].origin == owner
                && !self.waiting[index].reply.is_closed()
                && is_concurrent_query(&self.waiting[index].operation);
            if take {
                let operation = self
                    .waiting
                    .remove(index)
                    .expect("index checked against len while the queue was locked");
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
        owner_notify: Arc<tokio::sync::Notify>,
    ) -> Option<QueuedOperation> {
        if self.active.is_some() {
            return None;
        }
        while self
            .waiting
            .front()
            .is_some_and(|operation| operation.reply.is_closed())
        {
            #[cfg(feature = "test-observability")]
            {
                let cancelled = self.waiting.pop_front().expect("front checked");
                self.observation.record_terminal(
                    cancelled.observation,
                    CodeServiceTerminal::CancelledQueued,
                    None,
                );
            }
            #[cfg(not(feature = "test-observability"))]
            let _ = self.waiting.pop_front();
        }
        let operation = self.waiting.front()?;
        if operation.origin != owner {
            return None;
        }
        let operation = self
            .waiting
            .pop_front()
            .expect("front operation disappeared while queue was locked");
        #[cfg(feature = "test-observability")]
        self.observation
            .record_serialized_claim(operation.observation);
        self.active = Some(ActiveClaim {
            id: operation.id,
            caller: operation.caller.clone(),
            owner,
            owner_notify: Arc::clone(&owner_notify),
            cancelled: false,
        });
        Some(operation)
    }

    fn is_idle(&self) -> bool {
        self.active.is_none() && self.waiting.is_empty()
    }

    fn is_cancelled(&self, owner: SchedulerId, id: OperationId) -> bool {
        self.active
            .as_ref()
            .is_none_or(|active| active.owner != owner || active.id != id || active.cancelled)
    }

    fn complete(&mut self, owner: SchedulerId, id: OperationId) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.owner == owner && active.id == id)
        {
            self.active = None;
        }
    }

    pub(crate) fn cancel_caller(&mut self, caller: &DreamPid) {
        #[cfg(feature = "test-observability")]
        {
            let mut retained = VecDeque::with_capacity(self.waiting.len());
            while let Some(queued) = self.waiting.pop_front() {
                if &queued.caller == caller {
                    self.observation.record_terminal(
                        queued.observation,
                        CodeServiceTerminal::CancelledQueued,
                        None,
                    );
                } else {
                    retained.push_back(queued);
                }
            }
            self.waiting = retained;
        }
        #[cfg(not(feature = "test-observability"))]
        self.waiting.retain(|queued| &queued.caller != caller);
        if let Some(active) = self.active.as_mut()
            && &active.caller == caller
        {
            active.cancelled = true;
            active.owner_notify.notify_one();
        }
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
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    std::task::Poll::Pending
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                    std::task::Poll::Ready(None)
                }
            })
            .await;
            match received {
                Some(reply) => {
                    dreamvm_error::extra_reductions::charge_extra_reductions(reply.reductions);
                    reply
                        .outcome
                        .map(OffHeapTerm::into_term)
                        .map_err(OffHeapException::into_exception)
                }
                None => Err(code_service_exception("cancelled")),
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
        binary: OffHeapTerm,
    ) -> (
        dreamvm_interp::LoadBinaryPurgeClient,
        TrapFuture,
    ) {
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

pub(crate) struct PreparedCandidate {
    module: Atom,
    candidate: Arc<DreamModule>,
    info: LoadedModuleInfo,
    source: LoadedFilename,
}

pub(crate) enum SingleLoadKind {
    Ensure,
    /// `code:load_file/1` and `code:load_abs/1`, which preserve `not_purged`.
    Load,
    /// `code:load_binary/3`, whose validated candidate may request hard purge.
    LoadBinaryAutoPurge,
}

pub(crate) enum PreparedCodeOperation {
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
        reductions: u32,
    },
    StickDir {
        modules: Vec<Atom>,
        stick: bool,
        reductions: u32,
    },
    AddPath {
        path: std::path::PathBuf,
        prepend: bool,
        reductions: u32,
    },
    ReplacePath {
        application: String,
        path: std::path::PathBuf,
        reductions: u32,
    },
}

#[cfg(feature = "test-observability")]
fn prepared_module_count(operation: &Result<PreparedCodeOperation, String>) -> usize {
    match operation {
        Ok(PreparedCodeOperation::Single { .. }) => 1,
        Ok(PreparedCodeOperation::EnsureMany { candidates, .. })
        | Ok(PreparedCodeOperation::Atomic { candidates, .. })
        | Ok(PreparedCodeOperation::Finish { candidates, .. }) => candidates.len(),
        Ok(
            PreparedCodeOperation::Reply(_)
            | PreparedCodeOperation::StickDir { .. }
            | PreparedCodeOperation::AddPath { .. }
            | PreparedCodeOperation::ReplacePath { .. },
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
    phase: ActivePhase,
    #[cfg(feature = "test-observability")]
    observation: CodeServiceObservationTicket,
    #[cfg(feature = "test-observability")]
    apply_timer: Option<dreamvm_interp::code_service_observation::CodeServiceTimer>,
}

enum ActivePhase {
    Preparing,
    AwaitingLoadBinaryPurge {
        candidate: PreparedCandidate,
        reductions: u32,
    },
    Hook {
        runner: dreamvm_term::Pid,
        token: StagedModuleToken,
        candidate: Arc<DreamModule>,
        continuation: HookContinuation,
        reductions: u32,
    },
}

enum HookContinuation {
    Single {
        success: Term,
        failure: Term,
    },
    EnsureMany {
        module: Atom,
        remaining: VecDeque<PreparedCandidate>,
        errors: Vec<(Atom, &'static str)>,
    },
}

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("static atom"))
}

fn tuple(items: Vec<Term>) -> Term {
    Term::tuple(items)
}

fn charlist(value: &str) -> Term {
    value
        .as_bytes()
        .iter()
        .rev()
        .fold(Term::nil(), |tail, byte| {
            Term::cons(Term::int(*byte as i64), tail)
        })
}

fn unicode_charlist(value: &str) -> Term {
    value.chars().rev().fold(Term::nil(), |tail, ch| {
        Term::cons(Term::int(ch as i64), tail)
    })
}

fn code_error(reason: &str) -> Term {
    tuple(vec![atom("error"), atom(reason)])
}

fn stage_module_error_reason(error: &StageModuleError) -> &'static str {
    match error {
        StageModuleError::StickyDirectory { .. } => "sticky_directory",
        StageModuleError::NotPurged { .. } => "not_purged",
        StageModuleError::PendingCandidate { .. } => "pending_on_load",
        StageModuleError::GenerationExhausted { .. } => "system_limit",
    }
}

fn stage_module_error_module(error: &StageModuleError) -> &Atom {
    match error {
        StageModuleError::StickyDirectory { module }
        | StageModuleError::NotPurged { module }
        | StageModuleError::PendingCandidate { module }
        | StageModuleError::GenerationExhausted { module } => module,
    }
}

fn atomic_stage_error(error: &StageModuleError) -> Term {
    error_list(vec![(
        stage_module_error_module(error).clone(),
        stage_module_error_reason(error),
    )])
}

fn finish_loading_stage_error(error: &StageModuleError) -> Result<Term, Exception> {
    if matches!(error, StageModuleError::GenerationExhausted { .. }) {
        Err(Exception::system_limit_no_interner())
    } else {
        Ok(module_exception(
            stage_module_error_reason(error),
            [stage_module_error_module(error).clone()],
        ))
    }
}

fn code_service_exception(reason: &str) -> Exception {
    Exception::error(tuple(vec![atom("code_service"), atom(reason)]))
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
    matches!(
        operation,
        CodeServiceOperation::AllAvailable
            | CodeServiceOperation::ModuleStatus(_)
            | CodeServiceOperation::ModifiedModules
            | CodeServiceOperation::Which(_)
            | CodeServiceOperation::WhereIsFile(_)
            | CodeServiceOperation::ReleaseInstallCheck { .. }
    )
}

fn error_list(errors: Vec<(Atom, &'static str)>) -> Term {
    let list = errors
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, (module, reason)| {
            Term::cons(tuple(vec![Term::atom(module), atom(reason)]), tail)
        });
    tuple(vec![atom("error"), list])
}

fn module_exception(tag: &'static str, modules: impl IntoIterator<Item = Atom>) -> Term {
    let modules = modules
        .into_iter()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, module| {
            Term::cons(Term::atom(module), tail)
        });
    tuple(vec![atom(tag), modules])
}

fn prepare_candidate(
    module: Atom,
    source: LoadedFilename,
    bytes: &[u8],
    atom_table: &dreamvm_atom_table::AtomTable,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<PreparedCandidate, &'static str> {
    let repr = dreamvm_loader::parse_beam(bytes).map_err(|_| "badfile")?;
    if repr.name != module {
        return Err("badfile");
    }
    let info = repr.loaded_info();
    let candidate = dreamvm_ir::lower(&repr, &SchedAtomLowerer(atom_table), bif_table)
        .map(Arc::new)
        .map_err(|_| "badfile")?;
    Ok(PreparedCandidate {
        module,
        candidate,
        info,
        source,
    })
}

fn resolved_candidate(
    module: Atom,
    path: &CodePath,
    atom_table: &dreamvm_atom_table::AtomTable,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<PreparedCandidate, &'static str> {
    let resolved = path
        .resolve_module(&module)
        .map_err(|_| "nofile")?
        .ok_or("nofile")?;
    let source = LoadedFilename::Path(resolved.filename.clone());
    let prepared = dreamvm_code_server::prepare_resolved_module(
        &module,
        &resolved,
        &SchedAtomLowerer(atom_table),
        bif_table,
    )
    .map_err(|_| "badfile")?;
    Ok(PreparedCandidate {
        module,
        candidate: Arc::new(prepared.module),
        info: prepared.info,
        source,
    })
}

#[derive(Clone)]
struct StatusRecord {
    module: Atom,
    source: Option<LoadedFilename>,
    md5: Option<[u8; 16]>,
}

fn status_records(server: &CodeServer) -> HashMap<Atom, StatusRecord> {
    server
        .iter()
        .filter(|(_, entry)| entry.curr.is_some())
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
        .collect()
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
        Some(LoadedFilename::Path(source)) if source.as_os_str().is_empty() => "loaded",
        Some(LoadedFilename::Path(_)) => {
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
    code_server: &Arc<Mutex<CodeServer>>,
    path: &CodePath,
    #[cfg(feature = "test-observability")] observation: &CodeServiceObservation,
    #[cfg(feature = "test-observability")]
    observation_kind: dreamvm_interp::code_service_observation::CodeServiceOperationKind,
) -> Option<PreparedCodeOperation> {
    match operation {
        CodeServiceOperation::AllAvailable => {
            let server = code_server_lock!(code_server, observation, observation_kind);
            let mut entries = Vec::new();
            let mut covered = HashSet::new();
            let mut reductions = 0u32;
            for (name, entry) in server.iter().filter(|(_, entry)| entry.curr.is_some()) {
                reductions = reductions.saturating_add(1);
                let filename = match &entry.source_path {
                    Some(LoadedFilename::Path(path)) => charlist(&path.to_string_lossy()),
                    Some(LoadedFilename::Atom(name)) => atom(name),
                    None => atom("preloaded"),
                };
                covered.insert(name.as_str().to_owned());
                entries.push((name.as_str().to_owned(), filename, true));
            }
            for name in server.preloaded_names() {
                reductions = reductions.saturating_add(1);
                if covered.insert(name.as_str().to_owned()) {
                    entries.push((name.as_str().to_owned(), atom("preloaded"), true));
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
                        entries.push((name.to_owned(), charlist(&file.to_string_lossy()), false));
                    }
                }
            }
            let result = entries.into_iter().rev().fold(Term::nil(), |tail, entry| {
                Term::cons(
                    tuple(vec![
                        charlist(&entry.0),
                        entry.1,
                        atom(if entry.2 { "true" } else { "false" }),
                    ]),
                    tail,
                )
            });
            Some(PreparedCodeOperation::Reply(code_reply(
                Ok(result),
                reductions,
            )))
        }
        CodeServiceOperation::ModuleStatus(request) => {
            let server = code_server_lock!(code_server, observation, observation_kind);
            let records = status_records(&server);
            let mut reductions = 0u32;
            let status = |module: &Atom, reductions: &mut u32| {
                *reductions = reductions.saturating_add(1);
                atom(module_status(records.get(module), path))
            };
            let result = match request {
                ModuleStatusRequest::One(module) => status(&module, &mut reductions),
                ModuleStatusRequest::Many(modules) => {
                    modules.into_iter().rev().fold(Term::nil(), |tail, module| {
                        let value = status(&module, &mut reductions);
                        Term::cons(tuple(vec![Term::atom(module), value]), tail)
                    })
                }
                ModuleStatusRequest::All => records
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .fold(Term::nil(), |tail, module| {
                        let value = status(&module, &mut reductions);
                        Term::cons(tuple(vec![Term::atom(module), value]), tail)
                    }),
            };
            Some(PreparedCodeOperation::Reply(code_reply(
                Ok(result),
                reductions,
            )))
        }
        CodeServiceOperation::ModifiedModules => {
            let server = code_server_lock!(code_server, observation, observation_kind);
            let records = status_records(&server);
            let mut reductions = 0u32;
            let modified = records
                .values()
                .filter(|record| {
                    reductions = reductions.saturating_add(1);
                    module_status(Some(record), path) == "modified"
                })
                .cloned()
                .collect::<Vec<_>>();
            let result = modified
                .into_iter()
                .rev()
                .fold(Term::nil(), |tail, record| {
                    Term::cons(Term::atom(record.module.clone()), tail)
                });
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
        CodeServiceOperation::Which(module) => {
            let loaded = {
                let server = code_server_lock!(code_server, observation, observation_kind);
                server.is_loaded(&module).then(|| {
                    server
                        .source_path(&module)
                        .cloned()
                        .unwrap_or(LoadedFilename::Atom("preloaded".to_owned()))
                })
            };
            let result = match loaded {
                Some(LoadedFilename::Path(path)) => charlist(&path.to_string_lossy()),
                Some(LoadedFilename::Atom(name)) => {
                    Term::atom(Atom::from_utf8(name.as_bytes()).expect("stored atom filename"))
                }
                None => path
                    .which(&module)
                    .map(|path| charlist(&path.to_string_lossy()))
                    .unwrap_or_else(|| atom("non_existing")),
            };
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
            let result = tuple(vec![
                atom(RELEASE_INSTALL_CHECK_MARKER),
                atom(if mismatch {
                    RELEASE_INSTALL_MISMATCH
                } else {
                    RELEASE_INSTALL_CONTINUE
                }),
                unicode_charlist(&vsn),
            ]);
            Some(PreparedCodeOperation::Reply(code_reply(Ok(result), 1)))
        }
        _ => None,
    }
}

fn prepare_operation(
    operation: CodeServiceOperation,
    code_server: Arc<Mutex<CodeServer>>,
    path: CodePath,
    atom_table: Arc<dreamvm_atom_table::AtomTable>,
    bif_table: Arc<dreamvm_bif_erlang::BifTable>,
    #[cfg(feature = "test-observability")] observation: &CodeServiceObservation,
    #[cfg(feature = "test-observability")]
    observation_kind: dreamvm_interp::code_service_observation::CodeServiceOperationKind,
) -> Result<PreparedCodeOperation, String> {
    if matches!(
        operation,
        CodeServiceOperation::AllAvailable
            | CodeServiceOperation::ModuleStatus(_)
            | CodeServiceOperation::ModifiedModules
            | CodeServiceOperation::StickDir { .. }
            | CodeServiceOperation::AddPath { .. }
            | CodeServiceOperation::ReplacePath { .. }
            | CodeServiceOperation::Which(_)
            | CodeServiceOperation::WhereIsFile(_)
            | CodeServiceOperation::ReleaseInstallCheck { .. }
    ) {
        return prepare_query(
            operation,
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
        CodeServiceOperation::EnsureLoaded(module) => {
            reductions = reductions.saturating_add(1);
            if code_server_lock!(code_server, observation, observation_kind).is_loaded(&module) {
                return Ok(PreparedCodeOperation::Reply(code_reply(
                    Ok(tuple(vec![atom("module"), Term::atom(module)])),
                    reductions,
                )));
            }
            match resolved_candidate(module.clone(), &path, &atom_table, &bif_table) {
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
            let prepared = std::fs::read(&path)
                .map_err(|_| "nofile")
                .and_then(|bytes| {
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
            let bytes = binary
                .as_binary()
                .expect("validated code-service binary changed representation");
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
        CodeServiceOperation::EnsureModulesLoaded(modules) => {
            let mut candidates = Vec::new();
            let mut errors = Vec::new();
            let mut modules = modules;
            modules.sort_by(|left, right| left.as_str().cmp(right.as_str()));
            modules.dedup();
            for module in modules {
                reductions = reductions.saturating_add(1);
                if code_server_lock!(code_server, observation, observation_kind).is_loaded(&module)
                {
                    continue;
                }
                match resolved_candidate(module.clone(), &path, &atom_table, &bif_table) {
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
            prepare_atomic_inputs(inputs, &path, &atom_table, &bif_table, false)
        }
        CodeServiceOperation::FinishLoading(inputs) => {
            prepare_atomic_inputs(inputs, &path, &atom_table, &bif_table, true)
        }
        _ => Err("unrecognized code operation".to_string()),
    }
}

fn prepare_atomic_inputs(
    inputs: Vec<AtomicLoadInput>,
    path: &CodePath,
    atom_table: &dreamvm_atom_table::AtomTable,
    bif_table: &dreamvm_bif_erlang::BifTable,
    finish_loading: bool,
) -> Result<PreparedCodeOperation, String> {
    let mut names = inputs
        .iter()
        .map(|input| match input {
            AtomicLoadInput::Module(module) => module,
            AtomicLoadInput::Binary { module, .. } => module,
        })
        .cloned()
        .collect::<Vec<_>>();
    names.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    let mut duplicates = Vec::new();
    for pair in names.windows(2) {
        if pair[0] == pair[1] {
            duplicates.insert(0, (pair[0].clone(), "duplicated"));
        }
    }
    let mut reductions = 0u32;
    if !duplicates.is_empty() {
        let result = if finish_loading {
            module_exception(
                "duplicated",
                duplicates.into_iter().map(|(module, _)| module),
            )
        } else {
            error_list(duplicates)
        };
        return Ok(PreparedCodeOperation::Reply(code_reply(
            Ok(result),
            reductions,
        )));
    }

    let mut candidates = Vec::new();
    let mut errors = Vec::new();
    for input in inputs {
        reductions = reductions.saturating_add(1);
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
        if finish_loading {
            if candidates.len() > 1 {
                return Ok(PreparedCodeOperation::Reply(code_reply(
                    Err(Exception::system_limit_no_interner()),
                    reductions,
                )));
            }
        } else {
            return Ok(PreparedCodeOperation::Reply(code_reply(
                Ok(error_list(on_load)),
                reductions,
            )));
        }
    }
    Ok(if finish_loading {
        PreparedCodeOperation::Finish {
            candidates,
            reductions,
        }
    } else {
        PreparedCodeOperation::Atomic {
            candidates,
            reductions,
        }
    })
}

pub(crate) struct CodeOperationState {
    active: Option<ActiveOperation>,
}

impl CodeOperationState {
    pub(crate) fn new() -> Self {
        Self { active: None }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.is_some()
    }
}

impl Default for CodeOperationState {
    fn default() -> Self {
        Self::new()
    }
}

impl Scheduler {
    #[cfg(feature = "test-observability")]
    fn active_code_service_observation_kind(
        &self,
    ) -> dreamvm_interp::code_service_observation::CodeServiceOperationKind {
        self.code_operations
            .active
            .as_ref()
            .expect("code-server lock belongs to an active code operation")
            .observation
            .kind()
    }

    fn check_code_candidate(
        &self,
        module: &Arc<DreamModule>,
    ) -> Result<
        Vec<&'static dreamvm_nif::imports::BeamImportRegistration>,
        dreamvm_nif::imports::StrictImportViolation,
    > {
        self.env.native_imports.check_module_reload(
            module.name.atom().as_str(),
            |_, function, arity| {
                if module
                    .metadata
                    .exports
                    .iter()
                    .any(|(export, export_arity)| {
                        export.atom().as_str() == function && *export_arity == arity
                    })
                {
                    dreamvm_nif::imports::ImportTargetStatus::Ok
                } else {
                    dreamvm_nif::imports::ImportTargetStatus::MissingExport
                }
            },
        )
    }

    pub(super) fn drive_code_operations(&mut self) {
        self.cancel_code_operation_if_needed();
        self.drain_code_operation_preparations();
        self.advance_awaiting_load_binary_purge();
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
            let queued = queue.claim(self.id, Arc::clone(&self.io.sched_inbox_notify));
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
        let Some(queued) = queued else {
            return;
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
        let id = queued.id;
        self.code_operations.active = Some(ActiveOperation {
            id,
            reply: Some(queued.reply),
            load_binary_purge: queued.load_binary_purge,
            origin_notify: queued.origin_notify,
            phase: ActivePhase::Preparing,
            #[cfg(feature = "test-observability")]
            observation: queued.observation,
            #[cfg(feature = "test-observability")]
            apply_timer: None,
        });
        self.submit_code_operation(id, queued.operation);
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
            let work = move || {
                #[cfg(feature = "test-observability")]
                let _worker = worker_reservation.start();
                #[cfg(feature = "test-observability")]
                let preparation_timer = worker_observation.start_timer();
                let prepared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    accounting.run_tracked(|| {
                        prepare_query(
                            operation,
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
        let work = move || {
            #[cfg(feature = "test-observability")]
            let _worker = worker_reservation.start();
            #[cfg(feature = "test-observability")]
            let preparation_timer = worker_observation.start_timer();
            let prepared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                accounting.run_tracked(|| {
                    prepare_operation(
                        operation,
                        code_server,
                        path,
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
            {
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
        match operation {
            PreparedCodeOperation::Reply(reply) => self.finish_code_operation(reply),
            PreparedCodeOperation::StickDir {
                modules,
                stick,
                reductions,
            } => {
                let mut server = code_server_lock!(
                    self.env.code_server,
                    self.env.code_service_observation,
                    self.active_code_service_observation_kind()
                );
                for module in modules {
                    if stick {
                        server.stick_module(module);
                    } else {
                        server.unstick_module(&module);
                    }
                }
                drop(server);
                self.finish_code_operation(code_reply(Ok(atom("ok")), reductions));
            }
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
                reductions,
            } => self.install_finish_loading(candidates, reductions),
        }
    }

    fn install_single_code_operation(
        &mut self,
        kind: SingleLoadKind,
        prepared: PreparedCandidate,
        reductions: u32,
    ) {
        let module_term = Term::atom(prepared.module.clone());
        if matches!(kind, SingleLoadKind::Ensure)
            && code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            )
            .is_loaded(&prepared.module)
        {
            self.finish_code_operation(code_reply(
                Ok(tuple(vec![atom("module"), module_term])),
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
        let mut server = code_server_lock!(
            self.env.code_server,
            self.env.code_service_observation,
            self.active_code_service_observation_kind()
        );
        let staged = server.stage_module(
            Arc::clone(&prepared.candidate),
            prepared.info.clone(),
            Some(prepared.source.clone()),
        );
        if staged.is_ok() && prepared.info.on_load.is_some() {
            // The first staging flip publishes complete ImpT/ExpT before the
            // callback can run. Keep it in the producer critical section.
            self.env
                .modules
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .commit_etf_entries_for(&prepared.candidate);
        }
        drop(server);
        let token = match staged {
            Ok(token) => token,
            Err(StageModuleError::NotPurged { .. }) if auto_purge => {
                let state = code_server_lock!(
                    self.env.code_server,
                    self.env.code_service_observation,
                    self.active_code_service_observation_kind()
                )
                .load_binary_stage_state(&prepared.module);
                match state {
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
            Err(error) => {
                let reason = stage_module_error_reason(&error);
                self.finish_code_operation(code_reply(Ok(code_error(reason)), reductions));
                return;
            }
        };
        let success = tuple(vec![atom("module"), module_term]);
        if let Some(on_load) = prepared
            .info
            .on_load
            .as_ref()
            .map(|mfa| mfa.function.clone())
        {
            self.start_code_operation_hook(
                token,
                prepared.candidate,
                on_load,
                HookContinuation::Single {
                    success,
                    failure: code_error("on_load_failure"),
                },
                reductions,
            );
            return;
        }
        let reply = match self.commit_autoload_candidate(token, prepared.candidate) {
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
            self.finish_code_operation(code_reply(
                Ok(code_error("not_purged")),
                reductions,
            ));
            return;
        }
        active.phase = ActivePhase::AwaitingLoadBinaryPurge {
            candidate,
            reductions,
        };
        let marker = code_reply(
            Ok(atom(
                dreamvm_interp::LOAD_BINARY_PURGE_REQUIRED_MARKER,
            )),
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
            dreamvm_interp::LoadBinaryPurgeDecision::Continue => self
                .install_single_code_operation(
                    SingleLoadKind::LoadBinaryAutoPurge,
                    candidate,
                    reductions,
                ),
            dreamvm_interp::LoadBinaryPurgeDecision::Abort => self
                .finish_code_operation(code_reply(
                    Ok(code_error("not_purged")),
                    reductions,
                )),
            dreamvm_interp::LoadBinaryPurgeDecision::Waiting => {
                unreachable!("waiting decision returned above")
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
        let mut normal_diagnostics = HashMap::new();
        for candidate in &normal {
            match self.check_code_candidate(&candidate.candidate) {
                Ok(missing) => {
                    normal_diagnostics.insert(candidate.module.clone(), missing);
                }
                Err(error) => {
                    self.finish_code_operation(code_reply(
                        Ok(self.native_import_error_term(&error)),
                        reductions,
                    ));
                    return;
                }
            }
        }

        // OTP uses `finish_loading(Normal, true)`: preflight the full normal
        // set, then publish it while holding the code-server and dispatch locks
        // so observers see either the old set or the complete new set.
        let mut server = code_server_lock!(
            self.env.code_server,
            self.env.code_service_observation,
            self.active_code_service_observation_kind()
        );
        normal.retain(|candidate| !server.is_loaded(&candidate.module));
        let finish_error_start = errors.len();
        let mut loadable = Vec::new();
        for candidate in normal {
            if server.pending_module(&candidate.module).is_some() {
                errors.push((candidate.module, "pending_on_load"));
            } else if !server.can_load(&candidate.module) {
                errors.push((candidate.module, "not_purged"));
            } else {
                loadable.push(candidate);
            }
        }
        let mut staged = Vec::new();
        for candidate in loadable {
            let module = candidate.module.clone();
            match server.stage_module(
                Arc::clone(&candidate.candidate),
                candidate.info,
                Some(candidate.source),
            ) {
                Ok(token) => staged.push((token, candidate.module, candidate.candidate)),
                Err(error) => {
                    errors.push((module, stage_module_error_reason(&error)));
                }
            }
        }
        if errors.len() != finish_error_start {
            for (token, _, _) in staged {
                let _ = server.abort_staged_module(token);
            }
        } else if !staged.is_empty() {
            // A ghost-only ensure has no normal producer to publish. It must
            // not inherit explicit `finish_loading([])`'s code-index flip.
            let mut tokens = Vec::with_capacity(staged.len());
            let mut committed = Vec::with_capacity(staged.len());
            for (token, module, candidate) in staged {
                tokens.push(token);
                committed.push((module, candidate));
            }
            let (_, generation_receipt) = server
                .commit_staged_modules_for_publication(tokens)
                .expect("a batch-owned staged candidate remains current");
            let mut modules = self
                .env
                .modules
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            modules.commit_etf_entries_for_modules(
                committed.iter().map(|(_, candidate)| candidate.as_ref()),
            );
            for (module, candidate) in committed {
                modules.register(candidate);
                self.env.native_imports.record_module_reload(
                    module.as_str(),
                    normal_diagnostics
                        .get(&module)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]),
                );
            }
            self.env
                .module_generation
                .fetch_add(1, std::sync::atomic::Ordering::Release);
            self.env.code_load_epoch.bump();
            if let Err(error) = server.finish_generation_publication(generation_receipt) {
                tracing::error!(
                    error = %error,
                    "ensure-many publication could not retain native generation seals"
                );
            }
        }
        drop(server);
        self.continue_ensure_hooks(on_load, errors, reductions);
    }

    fn continue_ensure_hooks(
        &mut self,
        mut remaining: VecDeque<PreparedCandidate>,
        mut errors: Vec<(Atom, &'static str)>,
        reductions: u32,
    ) {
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
            let mut server = code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            );
            let staged = server.stage_module(
                Arc::clone(&candidate.candidate),
                candidate.info.clone(),
                Some(candidate.source),
            );
            if staged.is_ok() {
                self.env
                    .modules
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .commit_etf_entries_for(&candidate.candidate);
            }
            drop(server);
            match staged {
                Ok(token) => {
                    self.start_code_operation_hook(
                        token,
                        candidate.candidate,
                        candidate
                            .info
                            .on_load
                            .expect("partitioned on_load candidate")
                            .function,
                        HookContinuation::EnsureMany {
                            module,
                            remaining,
                            errors,
                        },
                        reductions,
                    );
                    return;
                }
                Err(error) => {
                    let reason = stage_module_error_reason(&error);
                    errors.push((module, reason));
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
        let server = code_server_lock!(
            self.env.code_server,
            self.env.code_service_observation,
            self.active_code_service_observation_kind()
        );
        let mut errors = Vec::new();
        for candidate in &candidates {
            if server.is_sticky(&candidate.module) {
                errors.push((candidate.module.clone(), "sticky_directory"));
            } else if !server.can_load(&candidate.module) {
                errors.push((candidate.module.clone(), "not_purged"));
            }
        }
        drop(server);
        if !errors.is_empty() {
            self.finish_code_operation(code_reply(Ok(error_list(errors)), reductions));
            return;
        }
        let mut diagnostics = HashMap::new();
        for candidate in &candidates {
            match self.check_code_candidate(&candidate.candidate) {
                Ok(missing) => {
                    diagnostics.insert(candidate.module.clone(), missing);
                }
                Err(error) => {
                    self.finish_code_operation(code_reply(
                        Ok(self.native_import_error_term(&error)),
                        reductions,
                    ));
                    return;
                }
            }
        }
        let mut server = code_server_lock!(
            self.env.code_server,
            self.env.code_service_observation,
            self.active_code_service_observation_kind()
        );
        let mut final_errors = Vec::new();
        for candidate in &candidates {
            if server.is_sticky(&candidate.module) {
                final_errors.push((candidate.module.clone(), "sticky_directory"));
            } else if !server.can_load(&candidate.module) {
                final_errors.push((candidate.module.clone(), "not_purged"));
            }
        }
        if !final_errors.is_empty() {
            drop(server);
            self.finish_code_operation(code_reply(Ok(error_list(final_errors)), reductions));
            return;
        }
        let staged = match server.stage_modules_atomically(
            candidates
                .iter()
                .map(|candidate| {
                    (
                        Arc::clone(&candidate.candidate),
                        candidate.info.clone(),
                        Some(candidate.source.clone()),
                    )
                })
                .collect(),
        ) {
            Ok(staged) => staged,
            Err(error) => {
                drop(server);
                self.finish_code_operation(code_reply(Ok(atomic_stage_error(&error)), reductions));
                return;
            }
        };
        let (_, generation_receipt) = server
            .commit_staged_modules_for_publication(staged)
            .expect("an atomic batch's staged candidates remain exact under the code-server lock");
        let mut modules = self
            .env
            .modules
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        modules.commit_etf_entries_for_modules(
            candidates
                .iter()
                .map(|candidate| candidate.candidate.as_ref()),
        );
        for candidate in candidates {
            let module = candidate.module.clone();
            modules.register(candidate.candidate);
            self.env.native_imports.record_module_reload(
                module.as_str(),
                diagnostics.get(&module).map(Vec::as_slice).unwrap_or(&[]),
            );
        }
        self.env
            .module_generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        self.env.code_load_epoch.bump();
        if let Err(error) = server.finish_generation_publication(generation_receipt) {
            tracing::error!(
                error = %error,
                "atomic publication could not retain native generation seals"
            );
        }
        drop(modules);
        drop(server);
        self.finish_code_operation(code_reply(Ok(atom("ok")), reductions));
    }

    fn install_finish_loading(&mut self, candidates: Vec<PreparedCandidate>, reductions: u32) {
        let server = code_server_lock!(
            self.env.code_server,
            self.env.code_service_observation,
            self.active_code_service_observation_kind()
        );
        let not_purged = candidates
            .iter()
            .filter(|candidate| !server.can_load(&candidate.module))
            .map(|candidate| candidate.module.clone())
            .collect::<Vec<_>>();
        drop(server);
        if !not_purged.is_empty() {
            self.finish_code_operation(code_reply(
                Ok(module_exception("not_purged", not_purged)),
                reductions,
            ));
            return;
        }

        let mut diagnostics = HashMap::new();
        for candidate in &candidates {
            match self.check_code_candidate(&candidate.candidate) {
                Ok(missing) => {
                    diagnostics.insert(candidate.module.clone(), missing);
                }
                Err(error) => {
                    self.finish_code_operation(code_reply(
                        Ok(self.native_import_error_term(&error)),
                        reductions,
                    ));
                    return;
                }
            }
        }

        let mut server = code_server_lock!(
            self.env.code_server,
            self.env.code_service_observation,
            self.active_code_service_observation_kind()
        );
        let not_purged = candidates
            .iter()
            .filter(|candidate| !server.can_load(&candidate.module))
            .map(|candidate| candidate.module.clone())
            .collect::<Vec<_>>();
        if !not_purged.is_empty() {
            drop(server);
            self.finish_code_operation(code_reply(
                Ok(module_exception("not_purged", not_purged)),
                reductions,
            ));
            return;
        }

        let staged = match server.stage_modules_atomically(
            candidates
                .iter()
                .map(|candidate| {
                    (
                        Arc::clone(&candidate.candidate),
                        candidate.info.clone(),
                        Some(candidate.source.clone()),
                    )
                })
                .collect(),
        ) {
            Ok(staged) => staged,
            Err(error) => {
                drop(server);
                self.finish_code_operation(code_reply(
                    finish_loading_stage_error(&error),
                    reductions,
                ));
                return;
            }
        };
        let (_, generation_receipt) = server
            .commit_staged_modules_for_publication(staged)
            .expect("finish_loading's staged candidates remain exact under the code-server lock");
        let mut modules = self
            .env
            .modules
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        modules.commit_etf_entries_for_modules(
            candidates
                .iter()
                .map(|candidate| candidate.candidate.as_ref()),
        );
        for candidate in candidates {
            let module = candidate.module.clone();
            modules.register(candidate.candidate);
            self.env.native_imports.record_module_reload(
                module.as_str(),
                diagnostics.get(&module).map(Vec::as_slice).unwrap_or(&[]),
            );
        }
        self.env
            .module_generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        self.env.code_load_epoch.bump();
        if let Err(error) = server.finish_generation_publication(generation_receipt) {
            tracing::error!(
                error = %error,
                "finish_loading publication could not retain native generation seals"
            );
        }
        drop(modules);
        drop(server);
        self.finish_code_operation(code_reply(Ok(atom("ok")), reductions));
    }

    fn native_import_error_term(
        &self,
        error: &dreamvm_nif::imports::StrictImportViolation,
    ) -> Term {
        let targets = error
            .missing
            .iter()
            .rev()
            .fold(Term::nil(), |tail, registration| {
                Term::cons(
                    tuple(vec![
                        Term::atom(Atom::known(registration.module)),
                        Term::atom(Atom::known(registration.function)),
                        Term::int(registration.arity as i64),
                    ]),
                    tail,
                )
            });
        tuple(vec![
            atom("error"),
            tuple(vec![atom("native_imports"), targets]),
        ])
    }

    fn start_code_operation_hook(
        &mut self,
        token: StagedModuleToken,
        candidate: Arc<DreamModule>,
        function: Atom,
        continuation: HookContinuation,
        reductions: u32,
    ) {
        let function = match self.env.atom_table.intern(function.as_str()) {
            Ok(function) => function,
            Err(_) => {
                let _ = code_server_lock!(
                    self.env.code_server,
                    self.env.code_service_observation,
                    self.active_code_service_observation_kind()
                )
                .abort_staged_module(token);
                self.fail_code_operation_hook(continuation, reductions);
                return;
            }
        };
        let runner = self.spawn_module_arc(
            Arc::clone(&candidate),
            EntryPoint {
                function,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        runner
            .local_parts(self.kernel.state().identity_domain())
            .expect("on-load runner must belong to this VM");
        if !self.has_task(&runner) {
            let _ = code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                self.active_code_service_observation_kind()
            )
            .abort_staged_module(token);
            self.fail_code_operation_hook(continuation, reductions);
            return;
        }
        let active = self
            .code_operations
            .active
            .as_mut()
            .expect("hook belongs to active code operation");
        active.phase = ActivePhase::Hook {
            runner,
            token,
            candidate,
            continuation,
            reductions,
        };
    }

    fn fail_code_operation_hook(&mut self, continuation: HookContinuation, reductions: u32) {
        match continuation {
            HookContinuation::Single { failure, .. } => {
                self.finish_code_operation(code_reply(Ok(failure), reductions));
            }
            HookContinuation::EnsureMany {
                module,
                remaining,
                mut errors,
            } => {
                errors.push((module, "on_load_failure"));
                self.continue_ensure_hooks(remaining, errors, reductions);
            }
        }
    }

    pub(super) fn finish_code_operation_hook(&mut self, result: &RunResult) {
        let runner = match result {
            RunResult::Exited(pid, _, _) | RunResult::Exception(pid, _) => pid,
            _ => return,
        };
        let Some(active) = self.code_operations.active.as_ref() else {
            return;
        };
        let ActivePhase::Hook {
            runner: expected, ..
        } = &active.phase
        else {
            return;
        };
        if expected != runner {
            return;
        }
        let mut active = self.code_operations.active.take().expect("active hook");
        let phase = std::mem::replace(&mut active.phase, ActivePhase::Preparing);
        let ActivePhase::Hook {
            token,
            candidate,
            continuation,
            reductions,
            ..
        } = phase
        else {
            unreachable!()
        };
        let hook_ok = matches!(
            result,
            RunResult::Exited(_, ExitReason::Normal, value)
                if matches!(value.view(), ReprView::Atom(value) if value.atom().as_str() == "ok")
        );
        match continuation {
            HookContinuation::Single { success, failure } => {
                let outcome = if hook_ok {
                    match self.commit_autoload_candidate(token, candidate) {
                        Ok(()) => Ok(success),
                        Err(error) => Err(code_service_exception(&error)),
                    }
                } else {
                    let _ = code_server_lock!(
                        self.env.code_server,
                        self.env.code_service_observation,
                        active.observation.kind()
                    )
                    .abort_staged_module(token);
                    Ok(failure)
                };
                self.complete_taken_code_operation(active, code_reply(outcome, reductions));
            }
            HookContinuation::EnsureMany {
                module,
                remaining,
                mut errors,
            } => {
                if hook_ok {
                    if self.commit_autoload_candidate(token, candidate).is_err() {
                        errors.push((module, "badfile"));
                    }
                } else {
                    let _ = code_server_lock!(
                        self.env.code_server,
                        self.env.code_service_observation,
                        active.observation.kind()
                    )
                    .abort_staged_module(token);
                    errors.push((module, "on_load_failure"));
                }
                self.code_operations.active = Some(active);
                self.continue_ensure_hooks(remaining, errors, reductions);
            }
        }
    }

    fn cancel_code_operation_if_needed(&mut self) {
        let Some(active) = self.code_operations.active.as_ref() else {
            return;
        };
        if active.load_binary_purge.as_ref().is_some_and(|control| {
            control.decision()
                == dreamvm_interp::LoadBinaryPurgeDecision::Continue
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
        let active = self
            .code_operations
            .active
            .take()
            .expect("active operation");
        #[cfg(feature = "test-observability")]
        let (observation, apply_timer) = (active.observation, active.apply_timer);
        if let ActivePhase::Hook { runner, token, .. } = active.phase {
            let _ = code_server_lock!(
                self.env.code_server,
                self.env.code_service_observation,
                observation.kind()
            )
            .abort_staged_module(token);
            runner
                .local_parts(self.kernel.state().identity_domain())
                .expect("on-load runner must belong to this VM");
            self.terminate_process_immediately(&runner, ExitReason::Abnormal(atom("killed")));
        }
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

    fn complete_taken_code_operation(&mut self, active: ActiveOperation, reply: CodeServiceReply) {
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
                control.complete(reply.outcome, reply.reductions);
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
            control.complete(reply.outcome, reply.reductions);
        }
        origin_notify.notify_one();
    }

    fn finish_code_operation_without_reply(&mut self) {
        let active = self
            .code_operations
            .active
            .take()
            .expect("active code operation");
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
    use std::sync::{Barrier, Mutex as StdMutex};
    use std::task::Poll;

    use super::*;

    fn two_generation_server(name: &str) -> (Arc<StdMutex<CodeServer>>, Atom) {
        let atoms = dreamvm_atom_table::AtomTable::default();
        let name_index = atoms.intern(name).expect("intern test module");
        let first = Arc::new(DreamModule::with_defaults(
            name_index.clone(),
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        ));
        let second = Arc::new(DreamModule::with_defaults(
            name_index,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        ));
        let name = first.name.atom().clone();
        let mut server = CodeServer::new();
        assert_eq!(
            server.load_module(Arc::clone(&first), first.loaded_info()),
            dreamvm_code_server::LoadResult::Loaded
        );
        assert_eq!(
            server.load_module(Arc::clone(&second), second.loaded_info()),
            dreamvm_code_server::LoadResult::Upgraded
        );
        (Arc::new(StdMutex::new(server)), name)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn existing_pending_purge_abort_retries_and_claim_survives_requester_drop() {
        let (pending_server, pending_name) = two_generation_server("pending_load_binary_wait");
        let pending_token = match pending_server
            .lock()
            .expect("code server lock")
            .prepare_old_callable_purge(&pending_name)
        {
            dreamvm_code_server::PrepareCallablePurge::Prepared(token) => token,
            other => panic!("expected pending purge token, got {other:?}"),
        };
        let pending_retry = match pending_server
            .lock()
            .expect("code server lock")
            .prepare_old_callable_purge(&pending_name)
        {
            dreamvm_code_server::PrepareCallablePurge::AlreadyPending(retry) => retry,
            other => panic!("expected exact pending retry, got {other:?}"),
        };
        let (pending_client, pending_service) = dreamvm_interp::load_binary_purge_control(
            pending_name.clone(),
        );
        assert!(pending_service.wait_for_existing_purge(pending_retry));
        let pending_barrier = Arc::new(Barrier::new(2));
        let abort_server = Arc::clone(&pending_server);
        let abort_barrier = Arc::clone(&pending_barrier);
        let abort = std::thread::spawn(move || {
            abort_barrier.wait();
            abort_server
                .lock()
                .expect("code server lock")
                .abort_old_callable_purge(pending_token)
                .expect("pending purge aborts");
        });
        pending_barrier.wait();
        abort.join().expect("abort thread");
        assert_eq!(
            pending_service.decision(),
            dreamvm_interp::LoadBinaryPurgeDecision::Waiting,
            "an aborted existing purge hands the live requester a fresh attempt"
        );
        let pending_future = pending_client.service_owned_existing_purge_future();
        let _ = pending_future.await.expect("pending retry wakes on abort");
        assert!(
            pending_client.needs_purge(),
            "an aborted existing purge leaves the live requester able to retry"
        );

        let (killing_server, killing_name) =
            two_generation_server("pending_then_killing_load_binary_wait");
        let killing_token = match killing_server
            .lock()
            .expect("code server lock")
            .prepare_old_callable_purge(&killing_name)
        {
            dreamvm_code_server::PrepareCallablePurge::Prepared(token) => token,
            other => panic!("expected pending purge token, got {other:?}"),
        };
        let killing_retry = match killing_server
            .lock()
            .expect("code server lock")
            .load_binary_stage_state(&killing_name)
        {
            dreamvm_code_server::LoadBinaryStageState::PurgePending(retry) => retry,
            other => panic!("expected exact pending retry, got {other:?}"),
        };
        let (killing_client, killing_service) =
            dreamvm_interp::load_binary_purge_control(killing_name);
        killing_service.install_notify(Arc::new(tokio::sync::Notify::new()));
        assert!(killing_service.wait_for_existing_purge(killing_retry));

        killing_server
            .lock()
            .expect("code server lock")
            .claim_hard_callable_purge(&killing_token)
            .expect("observed pending purge becomes irreversible");
        let drop_client = std::thread::spawn(move || drop(killing_client));
        drop_client.join().expect("client drop thread");
        assert_eq!(
            killing_service.decision(),
            dreamvm_interp::LoadBinaryPurgeDecision::Waiting,
            "requester teardown cannot abort an irreversibly claimed exact attempt"
        );
        let complete_server = Arc::clone(&killing_server);
        let complete = std::thread::spawn(move || {
            let mut server = complete_server.lock().expect("code server lock");
            server
                .complete_old_callable_purge(killing_token)
                .expect("claimed purge completes");
        });
        complete.join().expect("completion thread");
        assert_eq!(
            killing_service.decision(),
            dreamvm_interp::LoadBinaryPurgeDecision::Continue,
            "service ownership from Pending survives claim and requester teardown"
        );
    }

    #[test]
    fn staged_generation_exhaustion_maps_to_system_limit() {
        let module = Atom::from_utf8(b"generation_exhaustion").expect("test atom");
        let error = StageModuleError::GenerationExhausted {
            module: module.clone(),
        };
        assert_eq!(stage_module_error_reason(&error), "system_limit",);
        assert_eq!(
            atomic_stage_error(&error),
            error_list(vec![(module, "system_limit")]),
        );
        assert_eq!(
            finish_loading_stage_error(&error),
            Err(Exception::system_limit_no_interner()),
        );
    }

    #[test]
    fn live_batch_routes_use_atomic_code_server_staging() {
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

        assert_eq!(production.matches(".stage_modules_atomically(").count(), 2);
        assert_eq!(atomic.matches(".stage_modules_atomically(").count(), 1);
        assert_eq!(
            finish_loading.matches(".stage_modules_atomically(").count(),
            1,
        );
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
                .claim(SchedulerId::FIRST, Arc::new(tokio::sync::Notify::new()))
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
                let mut trap = service.submit(
                    caller.clone(),
                    CodeServiceOperation::AllAvailable,
                );
                let queued = queue
                    .lock()
                    .unwrap()
                    .waiting
                    .pop_front()
                    .expect("submitted operation is queued");
                assert!(
                    queued.reply.send(code_reply(Ok(atom("ok")), 0)).is_ok(),
                    "trap receiver remains live"
                );

                match Future::poll(trap.as_mut(), cx) {
                    Poll::Ready(Ok(result)) => assert!(
                        matches!(result.view(), ReprView::Atom(value) if value.atom().as_str() == "ok")
                    ),
                    Poll::Ready(Err(error)) => {
                        panic!("operation {operation} resolved with {error:?}")
                    }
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
