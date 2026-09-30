//! Scheduler-facing requests for explicit `code:*` operations.
//!
//! The interpreter validates BEAM arguments and hands normalized requests to
//! the scheduler. The scheduler owns blocking workers, generation changes,
//! `on_load` processes, and publication. Keeping the interface here avoids a
//! dependency from the interpreter back to `dreamvm-sched`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use dreamvm_code_server::LoadedFilename;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::TrapCompletion;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{Exception, OffHeapException};
use dreamvm_process::TrapFuture;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
use dreamvm_term::Pid;
use erly_symbols::Atom;

/// Bytes retained by a normalized `code:load_binary/3` request.
///
/// The selected service carries host bytes after copying them from the
/// caller's process heap. The old composition retains its detached term.
#[doc(hidden)]
#[cfg(feature = "term-heap-kernel-migration")]
pub type CodeServiceBinary = Vec<u8>;
/// Bytes retained by a normalized `code:load_binary/3` request.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type CodeServiceBinary = OffHeapTerm;

/// Private result tag for an off-thread release-registry check.
#[doc(hidden)]
pub const RELEASE_INSTALL_CHECK_MARKER: &str = "$dreamvm_release_install_check";

/// Decision atoms carried by a release-registry check result.
#[doc(hidden)]
pub const RELEASE_INSTALL_MISMATCH: &str = "mismatch";
#[doc(hidden)]
pub const RELEASE_INSTALL_CONTINUE: &str = "continue";

/// Private result consumed at interpreter slot entry before BEAM can observe it.
///
/// The code service returns this only after a `code:load_binary/3` candidate has
/// parsed, lowered, and passed strict native-import validation, but its old
/// generation slot still needs OTP's hard-purge protocol. The interpreter then
/// runs its existing CPC purge orchestration while the service retains the
/// validated candidate and its serialized code-operation claim.
#[doc(hidden)]
pub const LOAD_BINARY_PURGE_REQUIRED_MARKER: &str = "$dreamvm_load_binary_purge_required";

#[cfg(feature = "term-heap-kernel-migration")]
fn charge_load_binary_completion(outcome: TrapCompletion, reductions: u32) -> TrapCompletion {
    let TrapCompletion::Resume(recipe) = outcome;
    TrapCompletion::Resume(dreamvm_error::resume::with_reductions(recipe, reductions))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn charge_load_binary_completion(
    outcome: LoadBinaryPurgeCompletion,
    reductions: u32,
) -> LoadBinaryPurgeCompletion {
    dreamvm_error::extra_reductions::charge_extra_reductions(reductions);
    outcome
}

const LOAD_BINARY_PREPARING: u8 = 0;
const LOAD_BINARY_NEEDS_PURGE: u8 = 1;
const LOAD_BINARY_CONTINUE: u8 = 2;
const LOAD_BINARY_ABORT: u8 = 3;
const LOAD_BINARY_WAITING_EXISTING_PURGE: u8 = 4;
const LOAD_BINARY_FINAL_DELIVERED: u8 = 5;
const LOAD_BINARY_WAITING_EXISTING_PURGE_DEAD: u8 = 6;

#[cfg(not(feature = "term-heap-kernel-migration"))]
type LoadBinaryPurgeCompletion = Result<OffHeapTerm, OffHeapException>;
#[cfg(feature = "term-heap-kernel-migration")]
type LoadBinaryPurgeCompletion = TrapCompletion;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn load_binary_trap_completion(outcome: LoadBinaryPurgeCompletion) -> Result<Term, Exception> {
    outcome
        .map(OffHeapTerm::into_term)
        .map_err(OffHeapException::into_exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn load_binary_trap_completion(outcome: LoadBinaryPurgeCompletion) -> TrapCompletion {
    outcome
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn load_binary_purge_required_completion() -> Result<Term, Exception> {
    Ok(Term::atom(
        Atom::from_utf8(LOAD_BINARY_PURGE_REQUIRED_MARKER.as_bytes())
            .expect("private load-binary marker is a valid atom"),
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn load_binary_purge_required_completion() -> TrapCompletion {
    let marker = Atom::from_utf8(LOAD_BINARY_PURGE_REQUIRED_MARKER.as_bytes())
        .expect("private load-binary marker is a valid atom");
    TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
        let marker = builder.atom(marker)?;
        builder.select_result(marker)
    }))
}

struct LoadBinaryPurgeInner {
    module: Atom,
    decision: AtomicU8,
    completion: Mutex<Option<(LoadBinaryPurgeCompletion, u32)>>,
    completion_notify: tokio::sync::Notify,
    client_notify: tokio::sync::Notify,
    service_notify: Mutex<Option<Arc<tokio::sync::Notify>>>,
    existing_purge: Mutex<Option<dreamvm_code_server::CallableGenerationRetry>>,
}

impl LoadBinaryPurgeInner {
    fn wake_service(&self) {
        if let Some(notify) = self
            .service_notify
            .lock()
            .expect("load-binary purge notification is not poisoned")
            .as_ref()
        {
            notify.notify_one();
        }
    }

    fn wait_for_existing_purge(
        &self,
        expected: u8,
        retry: dreamvm_code_server::CallableGenerationRetry,
    ) -> bool {
        if self
            .decision
            .compare_exchange(
                expected,
                LOAD_BINARY_WAITING_EXISTING_PURGE,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return false;
        }
        if let Some(notify) = self
            .service_notify
            .lock()
            .expect("load-binary purge notification is not poisoned")
            .as_ref()
            .cloned()
        {
            retry.notify_on_resolution(notify);
        }
        let replaced = self
            .existing_purge
            .lock()
            .expect("load-binary existing purge is not poisoned")
            .replace(retry);
        assert!(
            replaced.is_none(),
            "one exact existing purge owns the handshake"
        );
        self.wake_service();
        true
    }

    fn settle_existing_resolution(&self, resolution: dreamvm_code_server::CallablePurgeResolution) {
        let (live_terminal, dead_terminal) = match resolution {
            dreamvm_code_server::CallablePurgeResolution::Completed => {
                (LOAD_BINARY_CONTINUE, LOAD_BINARY_CONTINUE)
            }
            dreamvm_code_server::CallablePurgeResolution::Aborted => {
                (LOAD_BINARY_NEEDS_PURGE, LOAD_BINARY_ABORT)
            }
        };
        let settled_live = self
            .decision
            .compare_exchange(
                LOAD_BINARY_WAITING_EXISTING_PURGE,
                live_terminal,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        let settled_dead = !settled_live
            && self
                .decision
                .compare_exchange(
                    LOAD_BINARY_WAITING_EXISTING_PURGE_DEAD,
                    dead_terminal,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok();
        if !settled_live && !settled_dead {
            return;
        }
        let _ = self
            .existing_purge
            .lock()
            .expect("load-binary existing purge is not poisoned")
            .take();
        self.client_notify.notify_one();
    }

    fn abandon_client(&self) {
        if self
            .decision
            .compare_exchange(
                LOAD_BINARY_WAITING_EXISTING_PURGE,
                LOAD_BINARY_WAITING_EXISTING_PURGE_DEAD,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.wake_service();
        }
    }
}

/// Process-owned half of one validated `load_binary` purge handshake.
///
/// This handle is move-only. For a purge owned by this process, dropping it
/// before the service receives a continue decision requests abort; dropping it
/// after continue cannot reopen the claimed old generation or cancel the
/// independently-owned code service. While observing an existing purge, drop
/// instead records that the requester is gone: completion still publishes,
/// while abort settles the retained load as `not_purged`.
#[doc(hidden)]
pub struct LoadBinaryPurgeClient {
    inner: Arc<LoadBinaryPurgeInner>,
}

impl LoadBinaryPurgeClient {
    /// Module whose validated candidate requested the purge.
    pub fn module(&self) -> &Atom {
        &self.inner.module
    }

    /// Whether the retained code operation is waiting for purge settlement.
    pub fn needs_purge(&self) -> bool {
        self.inner.decision.load(Ordering::Acquire) == LOAD_BINARY_NEEDS_PURGE
    }

    /// Whether a completed old-generation purge authorized publication.
    pub fn continued(&self) -> bool {
        self.inner.decision.load(Ordering::Acquire) == LOAD_BINARY_CONTINUE
    }

    /// Whether another exact purge attempt now owns terminal progress.
    pub fn independently_waiting(&self) -> bool {
        matches!(
            self.inner.decision.load(Ordering::Acquire),
            LOAD_BINARY_WAITING_EXISTING_PURGE | LOAD_BINARY_WAITING_EXISTING_PURGE_DEAD
        )
    }

    /// Transfer an existing exact purge observation to the retained service.
    pub fn wait_for_existing_purge(
        &self,
        retry: dreamvm_code_server::CallableGenerationRetry,
    ) -> bool {
        self.inner
            .wait_for_existing_purge(LOAD_BINARY_NEEDS_PURGE, retry)
    }

    /// Continue the retained validated candidate after hard purge completed.
    pub fn continue_after_purge(&self) -> bool {
        let continued = self
            .inner
            .decision
            .compare_exchange(
                LOAD_BINARY_NEEDS_PURGE,
                LOAD_BINARY_CONTINUE,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        if continued {
            self.inner.wake_service();
        }
        continued
    }

    /// Abort a pre-claim or failed purge attempt without publishing code.
    pub fn abort(&self) -> bool {
        let mut observed = self.inner.decision.load(Ordering::Acquire);
        loop {
            if !matches!(observed, LOAD_BINARY_PREPARING | LOAD_BINARY_NEEDS_PURGE) {
                return observed == LOAD_BINARY_ABORT;
            }
            match self.inner.decision.compare_exchange_weak(
                observed,
                LOAD_BINARY_ABORT,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.inner.wake_service();
                    return true;
                }
                Err(next) => observed = next,
            }
        }
    }

    /// Await the retained code operation's final BEAM-visible completion.
    ///
    /// # Panics
    ///
    /// Panics if the private completion mutex was poisoned by an earlier
    /// framework-invariant failure.
    pub fn completion_future(&self) -> TrapFuture {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            let (outcome, reductions) = loop {
                let notified = inner.completion_notify.notified();
                if let Some(completion) = inner
                    .completion
                    .lock()
                    .expect("load-binary purge completion is not poisoned")
                    .take()
                {
                    break completion;
                }
                notified.await;
            };
            load_binary_trap_completion(charge_load_binary_completion(outcome, reductions))
        })
    }

    /// Await either a retry marker or the retained operation's final result.
    ///
    /// The retained service observes the exact existing purge attempt. If that
    /// attempt aborts while this process is alive, it returns the private marker
    /// so slot entry can prepare a fresh attempt. If it becomes irreversible,
    /// requester teardown cannot cancel the service's terminal observation.
    ///
    /// # Panics
    ///
    /// Panics if the private completion mutex was poisoned by an earlier
    /// framework-invariant failure, or if the private retry marker is not a
    /// valid atom.
    pub fn service_owned_existing_purge_future(&self) -> TrapFuture {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            loop {
                let notified = inner.client_notify.notified();
                if let Some((outcome, reductions)) = inner
                    .completion
                    .lock()
                    .expect("load-binary purge completion is not poisoned")
                    .take()
                {
                    inner
                        .decision
                        .store(LOAD_BINARY_FINAL_DELIVERED, Ordering::Release);
                    return load_binary_trap_completion(charge_load_binary_completion(
                        outcome, reductions,
                    ));
                }
                if inner.decision.load(Ordering::Acquire) == LOAD_BINARY_NEEDS_PURGE {
                    return load_binary_purge_required_completion();
                }
                notified.await;
            }
        })
    }

    /// Whether the service-owned existing-purge future delivered its terminal
    /// result or destination recipe to the scheduler.
    pub fn final_delivered(&self) -> bool {
        self.inner.decision.load(Ordering::Acquire) == LOAD_BINARY_FINAL_DELIVERED
    }
}

impl Drop for LoadBinaryPurgeClient {
    fn drop(&mut self) {
        self.inner.abandon_client();
        let _ = self.abort();
        self.inner.wake_service();
    }
}

/// Code-service half of one validated `load_binary` purge handshake.
#[doc(hidden)]
pub struct LoadBinaryPurgeService {
    inner: Arc<LoadBinaryPurgeInner>,
}

/// Decision observed by the retained code-service lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum LoadBinaryPurgeDecision {
    /// The process has not settled the requested purge yet.
    Waiting,
    /// Hard purge completed and the retained candidate must continue.
    Continue,
    /// The process disappeared or the purge could not complete.
    Abort,
}

impl LoadBinaryPurgeService {
    /// Install the scheduler wake used by client decisions.
    ///
    /// # Panics
    ///
    /// Panics if either private coordination mutex was poisoned by an earlier
    /// framework-invariant failure.
    pub fn install_notify(&self, notify: Arc<tokio::sync::Notify>) {
        *self
            .inner
            .service_notify
            .lock()
            .expect("load-binary purge notification is not poisoned") = Some(Arc::clone(&notify));
        if let Some(retry) = self
            .inner
            .existing_purge
            .lock()
            .expect("load-binary existing purge is not poisoned")
            .as_ref()
        {
            retry.notify_on_resolution(notify);
        }
    }

    /// Publish the private intermediate completion after candidate validation.
    pub fn request_purge(&self) -> bool {
        self.inner
            .decision
            .compare_exchange(
                LOAD_BINARY_PREPARING,
                LOAD_BINARY_NEEDS_PURGE,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// Wait independently for another exact purge attempt to terminate.
    ///
    /// Dropping the client marks this wait dead rather than aborting the other
    /// attempt. Its completion still continues publication; its abort settles
    /// this retained load as `not_purged`.
    pub fn wait_for_existing_purge(
        &self,
        retry: dreamvm_code_server::CallableGenerationRetry,
    ) -> bool {
        self.inner
            .wait_for_existing_purge(LOAD_BINARY_PREPARING, retry)
    }

    /// Observe the coupled purge terminal without consuming it.
    ///
    /// # Panics
    ///
    /// Panics if the private existing-purge mutex was poisoned by an earlier
    /// framework-invariant failure.
    pub fn decision(&self) -> LoadBinaryPurgeDecision {
        let existing_resolution = if matches!(
            self.inner.decision.load(Ordering::Acquire),
            LOAD_BINARY_WAITING_EXISTING_PURGE | LOAD_BINARY_WAITING_EXISTING_PURGE_DEAD
        ) {
            self.inner
                .existing_purge
                .lock()
                .expect("load-binary existing purge is not poisoned")
                .as_ref()
                .and_then(dreamvm_code_server::CallableGenerationRetry::current_resolution)
        } else {
            None
        };
        if let Some(resolution) = existing_resolution {
            self.inner.settle_existing_resolution(resolution);
        }
        match self.inner.decision.load(Ordering::Acquire) {
            LOAD_BINARY_CONTINUE => LoadBinaryPurgeDecision::Continue,
            LOAD_BINARY_ABORT => LoadBinaryPurgeDecision::Abort,
            LOAD_BINARY_PREPARING | LOAD_BINARY_NEEDS_PURGE => LoadBinaryPurgeDecision::Waiting,
            LOAD_BINARY_WAITING_EXISTING_PURGE | LOAD_BINARY_WAITING_EXISTING_PURGE_DEAD => {
                LoadBinaryPurgeDecision::Waiting
            }
            LOAD_BINARY_FINAL_DELIVERED => LoadBinaryPurgeDecision::Continue,
            _ => unreachable!("load-binary purge decision is a closed enum"),
        }
    }

    /// Publish the operation's final result to the process completion future.
    ///
    /// # Panics
    ///
    /// Panics if the private completion mutex was poisoned by an earlier
    /// framework-invariant failure or if the one-shot completion was already
    /// published.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn complete(&self, outcome: Result<OffHeapTerm, OffHeapException>, reductions: u32) {
        self.complete_inner(outcome, reductions);
    }

    /// Publish the selected operation's destination-scoped final recipe.
    ///
    /// The recipe retains only process-independent owners or host DTOs until
    /// it installs through the exact destination resident.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn complete(&self, outcome: TrapCompletion, reductions: u32) {
        self.complete_inner(outcome, reductions);
    }

    fn complete_inner(&self, outcome: LoadBinaryPurgeCompletion, reductions: u32) {
        let replaced = self
            .inner
            .completion
            .lock()
            .expect("load-binary purge completion is not poisoned")
            .replace((outcome, reductions));
        assert!(replaced.is_none(), "load-binary completion is one-shot");
        self.inner.completion_notify.notify_one();
        self.inner.client_notify.notify_one();
    }
}

/// Construct the process and service halves of one load-binary handshake.
#[doc(hidden)]
pub fn load_binary_purge_control(module: Atom) -> (LoadBinaryPurgeClient, LoadBinaryPurgeService) {
    let inner = Arc::new(LoadBinaryPurgeInner {
        module,
        decision: AtomicU8::new(LOAD_BINARY_PREPARING),
        completion: Mutex::new(None),
        completion_notify: tokio::sync::Notify::new(),
        client_notify: tokio::sync::Notify::new(),
        service_notify: Mutex::new(None),
        existing_purge: Mutex::new(None),
    });
    (
        LoadBinaryPurgeClient {
            inner: Arc::clone(&inner),
        },
        LoadBinaryPurgeService { inner },
    )
}

/// A prepared input for `code:atomic_load/1`.
#[doc(hidden)]
pub enum AtomicLoadInput {
    /// Resolve this module through the VM code path.
    Module(Atom),
    /// Load the supplied BEAM bytes and retain the advisory filename.
    Binary {
        /// Module name the bytes are expected to declare.
        module: Atom,
        /// Advisory filename reported by `code:which/1` after publication.
        filename: LoadedFilename,
        /// Raw `.beam` container bytes.
        bytes: Vec<u8>,
    },
}

/// Which module-status result shape the caller requested.
#[doc(hidden)]
pub enum ModuleStatusRequest {
    /// `code:module_status/0`: report every loaded module.
    All,
    /// `code:module_status/1` with a single module argument.
    One(Atom),
    /// `code:module_status/1` with a list of modules.
    Many(Vec<Atom>),
}

/// Exact loaded boot-driver authority retained by one bootstrap load request.
/// The issuer is the current activated generation, not a synthetic PID.
#[doc(hidden)]
pub struct BootLoadOrigin(super::ExecutionModuleDispatchBorrow);

impl BootLoadOrigin {
    pub(super) fn new(owner: super::ExecutionModuleDispatchBorrow) -> Self { Self(owner) }
    /// Retain the same issuing execution authority for scheduler completion.
    pub fn retain(&self) -> Self { Self(self.0.shared()) }
    /// Verify the issuing authority against the VM's current driver generation.
    pub fn matches(&self, module: &dreamvm_code_server::ActivatedExecutionModule) -> bool {
        self.0.module().module_name().as_str() == "dreamvm_boot_driver"
            && core::ptr::eq(self.0.activated_module(), module)
    }
}

/// Normalized work accepted by the scheduler-owned code service.
///
/// Each variant is validated code work or an exact VM metadata read:
/// argument shapes are checked at the BIF boundary, so the scheduler receives
/// typed values rather than raw terms.
#[doc(hidden)]
pub enum CodeServiceOperation {
    /// Read exact VM code metadata for an ordered native-process observation.
    #[cfg(feature = "term-heap-kernel-migration")]
    NativeInfo(dreamvm_process::NativeResidentSnapshot),
    /// `code:ensure_loaded/1`.
    EnsureLoaded(Atom),
    /// Successful `primLoad` work issued by the retained boot-driver generation.
    BootEnsureLoaded {
        /// Canonical module requested by the boot script.
        module: Atom,
        /// Exact issuing loaded-module authority.
        origin: BootLoadOrigin,
    },
    /// `code:ensure_modules_loaded/1`.
    EnsureModulesLoaded(Vec<Atom>),
    /// `code:load_file/1`: resolve the module through the code path.
    LoadFile(Atom),
    /// `code:load_abs/1`: load from an explicit path with no `.beam` suffix.
    LoadAbs {
        /// Module name derived from the path's basename.
        module: Atom,
        /// Absolute path, suffix already appended.
        path: PathBuf,
    },
    /// Canonical `code:load_binary/3` path, including metadata, `on_load`, and
    /// the interpreter's validated old-generation auto-purge continuation.
    /// Valid calls require the scheduler-owned code service; contexts without
    /// it retain only invalid-argument shaping and read-only queries.
    LoadBinary {
        /// Module name the binary is expected to declare.
        module: Atom,
        /// Advisory filename reported by `code:which/1` after publication.
        filename: LoadedFilename,
        /// Host-owned container bytes in the selected authority.
        binary: CodeServiceBinary,
    },
    /// `code:atomic_load/1`: prepare and commit a set of modules as one unit.
    AtomicLoad(Vec<AtomicLoadInput>),
    /// `erlang:finish_loading/1`: validate and claim prepared modules after
    /// preceding code transactions leave the serialized loading lane.
    #[cfg(feature = "term-heap-kernel-migration")]
    FinishLoading {
        /// The same VM registry that minted the loader capabilities.
        registry: Arc<dreamvm_bif_erlang::prepared_code::PreparedCodeRegistry>,
        /// Typed capabilities in caller order, retained while waiting.
        handles: Vec<dreamvm_term::MagicPayload>,
    },
    /// Commit detached images already claimed by the legacy interpreter.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    FinishLoading {
        /// Detached images in the caller's exact list order.
        inputs: Vec<AtomicLoadInput>,
        /// Exclusive handle owner, restored on every non-installing terminal.
        claim: dreamvm_bif_erlang::prepared_code::PreparedCodeBatchClaim,
    },
    /// Complete one successful pending `-on_load` generation through the
    /// scheduler's serialized publication lane.
    ///
    /// The interpreter supplies only the canonical module identity. The
    /// service derives and consumes the exact pending candidate inside the
    /// same transaction that publishes scheduler dispatch and seals the
    /// generation receipt.
    FinishAfterOnLoad(Atom),
    /// `code:all_available/0`.
    AllAvailable,
    /// `code:module_status/0,1`.
    ModuleStatus(ModuleStatusRequest),
    /// `code:modified_modules/0`.
    ModifiedModules,
    /// `code:stick_dir/1` (`stick` true) and `code:unstick_dir/1` (false).
    StickDir {
        /// Directory to mark sticky or clear.
        path: PathBuf,
        /// `true` for `stick_dir/1`, `false` for `unstick_dir/1`.
        stick: bool,
    },
    /// `code:stick_mod/1` (`stick` true) and `code:unstick_mod/1` (false).
    StickModule {
        /// Module whose sticky flag changes.
        module: Atom,
        /// `true` for `stick_mod/1`, `false` for `unstick_mod/1`.
        stick: bool,
    },
    /// `code:add_path/1` family.
    AddPath {
        /// Directory to insert into the code path.
        path: PathBuf,
        /// `true` for `code:add_patha/1,2`, which inserts at the head.
        prepend: bool,
    },
    /// `code:add_paths/1` family after argument normalization.
    AddPaths {
        /// Valid and invalid candidate directories in caller order.
        paths: Vec<PathBuf>,
        /// `true` for `code:add_pathsa/1,2`, which folds head insertion.
        prepend: bool,
    },
    /// `code:replace_path/2`.
    ReplacePath {
        /// Application name whose path entry is replaced.
        application: String,
        /// Replacement directory.
        path: PathBuf,
    },
    /// `code:del_path/1`.
    DelPath(String),
    /// `code:set_path/1,2` after element normalization.
    SetPath(Vec<PathBuf>),
    /// `code:delete/1` and its raw `erlang:delete_module/1` primitive.
    Delete {
        /// Module whose current generation moves to the old slot.
        module: Atom,
        /// Preserve the raw primitive's `undefined` and `badarg` terminals.
        raw: bool,
    },
    /// `code:which/1`.
    Which(Atom),
    /// `code:where_is_file/1`.
    WhereIsFile(String),
    /// Off-thread release-registry check behind `release_handler` installs.
    ReleaseInstallCheck {
        /// Release root directory to inspect.
        root: PathBuf,
        /// Release version being installed.
        vsn: String,
    },
}

/// Per-scheduler submission handle installed in [`crate::ProcessBifCtx`].
///
/// Implementations must return a future that resolves only after scheduler
/// publication (or rollback) is complete. Dropping the future cancels the
/// caller's interest; the service remains responsible for releasing any
/// staged candidate or hook process.
pub trait CodeService: Send + Sync {
    /// Submit one normalized operation on behalf of `caller`.
    fn submit(&self, caller: Pid, operation: CodeServiceOperation) -> TrapFuture;

    /// Submit canonical `code:load_binary/3` with its private purge handshake.
    fn submit_load_binary(
        &self,
        caller: Pid,
        module: Atom,
        filename: LoadedFilename,
        binary: CodeServiceBinary,
    ) -> (LoadBinaryPurgeClient, TrapFuture);
}

/// Shared trait-object handle used by a process slot.
pub type CodeServiceHandle = Arc<dyn CodeService>;

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "term-heap-kernel-migration")]
    use dreamvm_error::{
        Class, ResumeContext, ResumeContextTerminal, ResumeDestination, ResumeFailure,
    };
    #[cfg(feature = "term-heap-kernel-migration")]
    use dreamvm_term::PreparedTermBuildPlan;

    #[cfg(feature = "term-heap-kernel-migration")]
    #[derive(Default)]
    struct SelectedDestination {
        built_returns: usize,
        built_raises: usize,
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    impl ResumeDestination for SelectedDestination {
        fn install_return_owned_term(
            &mut self,
            _value: dreamvm_term::OwnedTerm,
        ) -> Result<(), ResumeFailure> {
            unreachable!("code-service results build at the destination")
        }

        fn install_return_term(
            &mut self,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.built_returns += 1;
            Ok(())
        }

        fn install_raise_term(
            &mut self,
            _class: Class,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.built_raises += 1;
            Ok(())
        }

        fn install_raise_owned_exception(
            &mut self,
            _exception: dreamvm_error::OwnedException,
        ) -> Result<(), ResumeFailure> {
            unreachable!("code-service failures build at the destination")
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn settle_selected_return(
        completion: TrapCompletion,
        destination: &mut SelectedDestination,
    ) -> u32 {
        let TrapCompletion::Resume(recipe) = completion;
        let mut context = ResumeContext::new(destination);
        let disposition = recipe.resume(&mut context).expect("destination settlement");
        assert!(disposition.returned());
        let reductions = context.take_reductions();
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        reductions
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_completion_and_retry_marker_settle_at_the_destination() {
        let mut destination = SelectedDestination::default();
        settle_selected_return(
            load_binary_trap_completion(TrapCompletion::Resume(
                dreamvm_error::resume::return_build(|builder| {
                    let value = builder.small(17)?;
                    builder.select_result(value)
                }),
            )),
            &mut destination,
        );
        assert_eq!(destination.built_returns, 1);

        settle_selected_return(load_binary_purge_required_completion(), &mut destination);
        assert_eq!(destination.built_returns, 2);

        let TrapCompletion::Resume(recipe) = load_binary_trap_completion(TrapCompletion::Resume(
            dreamvm_error::resume::raise_build(Class::Error, |builder| {
                let reason = builder.atom(Atom::known("badarg"))?;
                builder.select_result(reason)
            }),
        ));
        let mut context = ResumeContext::new(&mut destination);
        let disposition = recipe.resume(&mut context).expect("exception settlement");
        assert!(disposition.raised());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Raised);
        assert_eq!(destination.built_raises, 1);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[tokio::test(flavor = "current_thread")]
    async fn selected_purge_control_moves_one_recipe_to_the_destination() {
        let module = Atom::known("selected_purge_completion");
        let (client, service) = load_binary_purge_control(module);
        service.complete(
            TrapCompletion::Resume(dreamvm_error::resume::return_build(|builder| {
                let value = builder.small(23)?;
                builder.select_result(value)
            })),
            5,
        );

        let mut destination = SelectedDestination::default();
        assert_eq!(
            settle_selected_return(client.completion_future().await, &mut destination),
            5,
        );
        assert_eq!(destination.built_returns, 1);
    }

    #[test]
    fn aborted_existing_purge_cannot_publish_retry_to_a_dead_requester() {
        let module = Atom::from_utf8(b"load_binary_dead_pending").expect("test atom");
        let (client, service) = load_binary_purge_control(module);
        service
            .inner
            .decision
            .store(LOAD_BINARY_WAITING_EXISTING_PURGE, Ordering::Release);

        // Requester Drop and terminal resolution compete on one atomic state.
        // Force Drop to win Waiting -> WaitingDead, then prove Aborted cannot
        // publish NeedsPurge to the absent requester.
        std::thread::spawn(move || drop(client))
            .join()
            .expect("requester drop thread");
        assert_eq!(
            service.inner.decision.load(Ordering::Acquire),
            LOAD_BINARY_WAITING_EXISTING_PURGE_DEAD
        );

        service
            .inner
            .settle_existing_resolution(dreamvm_code_server::CallablePurgeResolution::Aborted);
        assert_eq!(
            service.decision(),
            LoadBinaryPurgeDecision::Abort,
            "the retained lane must not wait for a retry marker with no consumer"
        );
    }
}
