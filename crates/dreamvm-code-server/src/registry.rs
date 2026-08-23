//! Module registry with current, old, and non-callable pending generations.
//!
//! Each registered module has at most two published generations and one
//! non-callable pending candidate:
//!
//! - `curr` (current): the version used for new MFA and external-fun calls.
//! - `old`: the previous version, retained until the purge protocol retires it.
//! - `pending`: a replacement awaiting its `on_load` result.
//!
//! Staging never changes the callable generations. A successful hook commits
//! the complete candidate, moving `curr` to `old` when necessary. A failed hook
//! drops only the candidate. Staging is rejected if a candidate is pending or
//! both callable slots are occupied; an old generation left by deletion does
//! not block the empty current slot. [`CodeServer::load_module`] keeps the
//! older immediate stage-and-commit behavior for callers without a hook
//! transaction.
//!
//! # Process-stack scanning
//!
//! Deciding which processes hold live frames in the old instance of a module
//! is the key step in `soft_purge` and `purge`. It cannot be answered from the
//! process table alone: a process's live frames are part of its interpreter
//! state, reachable only when the interpreter runs that process's slot. The
//! purge orchestrator in `dreamvm-interp` therefore asks every process to
//! perform a `check_process_code` frame scan, traps, and collects the results.
//! Before that scan, the code server changes the old callable record from
//! `Old` to `PurgePending`. A local-fun call that resolves to it receives a
//! wakeable retry instead of entering during the scan. Callable holders match
//! the opaque scan identity by code-server and generation identity; explicit
//! Direct holders use module object identity. A false soft scan aborts the
//! exact attempt and reopens old entry. A successful scan completes it. Hard
//! purge first claims the exact attempt as `PurgeKilling`, then signals the
//! holders and completes without reopening entry.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use dreamvm_ir::DreamModule;
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_process::{ExitReason, ProcessTable, Signal};
use dreamvm_term::FunClosure;
use erly_symbols::{Atom, Pid as ErlPid};
use thiserror::Error;

use crate::code_path::{CodePath, ModuleReadError};

// ---------------------------------------------------------------------------
// ModuleGeneration
// ---------------------------------------------------------------------------

/// Which module generation: current (primary) or old (awaiting purge).
///
/// OTP represents this with two code indices; DREAM uses an explicit enum for
/// clarity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleGeneration {
    /// The active (primary) code version used for new calls.
    Current,
    /// The previous version, retained until purged.
    Old,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateGenerationCursor {
    Next(NonZeroU64),
    Exhausted,
}

impl CandidateGenerationCursor {
    const fn new() -> Self {
        Self::Next(NonZeroU64::MIN)
    }

    #[cfg(test)]
    const fn starting_at(next: NonZeroU64) -> Self {
        Self::Next(next)
    }

    fn issue(&mut self) -> Option<NonZeroU64> {
        let Self::Next(current) = *self else {
            return None;
        };
        *self = current
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .map(Self::Next)
            .unwrap_or(Self::Exhausted);
        Some(current)
    }
}

// ---------------------------------------------------------------------------
// LoadedFilename
// ---------------------------------------------------------------------------

/// The loaded-from filename recorded for a module generation.
///
/// OTP's `loaded_filename()` type is `file:filename() | 'cover_compiled' |
/// 'preloaded'`. The filename is stored verbatim in the module database and
/// surfaced unchanged by `code:which/1` and `code:is_loaded/1`. Crucially, the
/// term type is preserved: a charlist path stays a charlist; an atom filename
/// stays an atom.
///
/// `Option<PathBuf>` alone could not represent this: an atom filename (for
/// example the `cover` tool's `code:load_binary(Mod, cover_compiled, Bin)`)
/// was coerced to a path string, so `code:which(Mod)` returned a charlist
/// where OTP returns the atom `cover_compiled`. That broke `cover`'s
/// `get_compiled_still_loaded`, which filters on
/// `code:which(Module) =:= cover_compiled`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadedFilename {
    /// A filesystem path (a charlist in OTP, e.g. from `ensure_loaded` or a
    /// `code:load_binary/3` call whose `Filename` argument was a charlist).
    Path(PathBuf),
    /// An atom filename, preserved verbatim. OTP uses `cover_compiled`
    /// (the `cover` tool) and `preloaded`; user code may pass any atom to
    /// `code:load_binary/3`.
    Atom(String),
}

impl LoadedFilename {
    /// A reference to the static `preloaded` atom filename value.
    ///
    /// Used by `CodeServer::source_path` to return a borrowed `&LoadedFilename`
    /// for ERTS preloaded modules that have no heap-allocated `source_path` entry.
    pub(crate) fn preloaded_ref() -> &'static LoadedFilename {
        static PRELOADED: std::sync::OnceLock<LoadedFilename> = std::sync::OnceLock::new();
        PRELOADED.get_or_init(|| LoadedFilename::Atom("preloaded".to_owned()))
    }
}

// ---------------------------------------------------------------------------
// PendingModule
// ---------------------------------------------------------------------------

/// A module generation staged for `on_load` validation but not yet callable.
///
/// The executable module, durable loader metadata, and loaded filename stay in
/// one value so committing cannot publish a generation with mismatched
/// metadata. A pending module is visible only through
/// [`CodeServer::pending_module`]; current-module lookup and loaded-state
/// reporting deliberately ignore it.
#[derive(Debug, Clone)]
pub struct PendingModule {
    module: Arc<DreamModule>,
    info: LoadedModuleInfo,
    source_path: Option<LoadedFilename>,
    /// Module-keyed Rustler registration attached to this exact candidate.
    ///
    /// The declaration inventory is process-wide and immutable; whether it has
    /// been loaded is VM-local generation state and therefore travels with the
    /// candidate through commit or abort.
    nif: Option<ModuleNifBinding>,
    generation: NonZeroU64,
}

impl PendingModule {
    /// The executable candidate. Clone the `Arc` when a hook runner needs to
    /// execute it without making the candidate current.
    pub fn module(&self) -> &Arc<DreamModule> {
        &self.module
    }

    /// The candidate's durable loaded-generation metadata.
    pub fn info(&self) -> &LoadedModuleInfo {
        &self.info
    }

    /// The candidate's loaded-from filename, preserving path-versus-atom type.
    pub fn source_path(&self) -> Option<&LoadedFilename> {
        self.source_path.as_ref()
    }
}

/// Exclusive authority to finalize one staged candidate.
///
/// Tokens are intentionally non-`Clone`: the load coordinator transfers the
/// one finalization capability to the `on_load` transaction. A token is scoped
/// to its originating code server and candidate generation, so a late result
/// from an aborted candidate cannot commit or abort a newer candidate for the
/// same module.
#[must_use = "a staged candidate remains pending until its token is committed or aborted"]
pub struct StagedModuleToken {
    module: Atom,
    code_server_id: u64,
    generation: NonZeroU64,
}

impl StagedModuleToken {
    /// Module whose candidate this token owns.
    pub fn module(&self) -> &Atom {
        &self.module
    }
}

impl std::fmt::Debug for StagedModuleToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedModuleToken")
            .field("module", &self.module)
            .finish_non_exhaustive()
    }
}

// Native committed-generation authority.

/// Code-server-owned lifecycle of one sealed native-capable generation.
///
/// This value is maintainer diagnostics only. It carries no generation
/// identity and grants no access to the retained module or seal.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommittedGenerationLifecycle {
    /// The generation is the callable current version.
    Current,
    /// The generation is retained as old code.
    Old,
    /// The generation was discarded by rollback or failed post-load work.
    Replaced,
    /// Purge has closed new use and is retiring the generation.
    Purging,
    /// The generation is terminal and cannot authorize native work.
    Retired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GenerationRecordState {
    Prepared,
    Abandoned,
    Sealed(CommittedGenerationLifecycle),
}

#[derive(Debug)]
struct GenerationLifecycleState {
    state: GenerationRecordState,
    revision: u64,
    revision_exhausted: bool,
}

struct NativeGenerationAuthority {
    _service: dreamvm_native_code::NativeCodeCodeServerWitness,
}

struct GenerationRecord {
    authority: Arc<NativeGenerationAuthority>,
    _generation: NonZeroU64,
    module: Arc<DreamModule>,
    lifecycle: Mutex<GenerationLifecycleState>,
}

impl std::fmt::Debug for GenerationRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GenerationRecord")
            .field("lifecycle", &self.snapshot())
            .finish_non_exhaustive()
    }
}

impl GenerationRecord {
    fn prepared(
        authority: Arc<NativeGenerationAuthority>,
        generation: NonZeroU64,
        module: Arc<DreamModule>,
    ) -> Self {
        Self {
            authority,
            _generation: generation,
            module,
            lifecycle: Mutex::new(GenerationLifecycleState {
                state: GenerationRecordState::Prepared,
                revision: 0,
                revision_exhausted: false,
            }),
        }
    }

    fn seal_current(&self) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            lifecycle.state,
            GenerationRecordState::Prepared,
            "only one prepared generation record can be sealed"
        );
        lifecycle.revision = 1;
        lifecycle.state = GenerationRecordState::Sealed(CommittedGenerationLifecycle::Current);
    }

    fn abandon_prepared(&self) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if lifecycle.state == GenerationRecordState::Prepared {
            lifecycle.state = GenerationRecordState::Abandoned;
        }
    }

    fn is_prepared(&self) -> bool {
        self.lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state
            == GenerationRecordState::Prepared
    }

    fn transition(&self, next: CommittedGenerationLifecycle) -> bool {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let legal = matches!(
            (lifecycle.state, next),
            (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Current),
                CommittedGenerationLifecycle::Old | CommittedGenerationLifecycle::Replaced
            ) | (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Old),
                CommittedGenerationLifecycle::Current | CommittedGenerationLifecycle::Purging
            ) | (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Replaced),
                CommittedGenerationLifecycle::Retired
            ) | (
                GenerationRecordState::Sealed(CommittedGenerationLifecycle::Purging),
                CommittedGenerationLifecycle::Retired
            )
        );
        if !legal {
            return lifecycle.state
                == GenerationRecordState::Sealed(CommittedGenerationLifecycle::Retired)
                && next == CommittedGenerationLifecycle::Retired;
        }
        let Some(revision) = lifecycle.revision.checked_add(1) else {
            lifecycle.revision_exhausted = true;
            lifecycle.state = GenerationRecordState::Sealed(CommittedGenerationLifecycle::Retired);
            return false;
        };
        lifecycle.revision = revision;
        lifecycle.state = GenerationRecordState::Sealed(next);
        true
    }

    fn snapshot(&self) -> CommittedGenerationSnapshot {
        let lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = match lifecycle.state {
            GenerationRecordState::Prepared | GenerationRecordState::Abandoned => None,
            GenerationRecordState::Sealed(state) => Some(state),
        };
        CommittedGenerationSnapshot {
            state,
            revision: lifecycle.revision,
            revision_exhausted: lifecycle.revision_exhausted,
        }
    }
}

/// The sole durable native capability for one completely published generation.
///
/// The value is retained privately by the code-server generation slot. It is
/// deliberately non-`Clone`, exposes no module or identity query, and has no
/// public take-by-name path. Later binding work must receive an exact
/// postcommit generation lease rather than reconstructing this value.
struct CommittedGenerationSeal {
    record: Arc<GenerationRecord>,
}

impl std::fmt::Debug for CommittedGenerationSeal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommittedGenerationSeal")
            .field("lifecycle", &self.record.snapshot())
            .finish_non_exhaustive()
    }
}

impl Drop for CommittedGenerationSeal {
    fn drop(&mut self) {
        let state = self.record.snapshot().state;
        match state {
            Some(CommittedGenerationLifecycle::Current)
            | Some(CommittedGenerationLifecycle::Old) => {
                let intermediate = if state == Some(CommittedGenerationLifecycle::Old) {
                    CommittedGenerationLifecycle::Purging
                } else {
                    CommittedGenerationLifecycle::Replaced
                };
                if self.record.transition(intermediate) {
                    let _ = self
                        .record
                        .transition(CommittedGenerationLifecycle::Retired);
                }
            }
            Some(CommittedGenerationLifecycle::Replaced)
            | Some(CommittedGenerationLifecycle::Purging) => {
                let _ = self
                    .record
                    .transition(CommittedGenerationLifecycle::Retired);
            }
            Some(CommittedGenerationLifecycle::Retired) | None => {}
        }
    }
}

/// Value-only maintainer snapshot of one retained committed generation.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommittedGenerationSnapshot {
    /// Current lifecycle, or `None` before the postcommit seal point.
    pub state: Option<CommittedGenerationLifecycle>,
    /// Checked route/lifecycle revision. It never wraps.
    pub revision: u64,
    /// Whether a requested transition exhausted the revision space and closed
    /// the capability instead of wrapping.
    pub revision_exhausted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GenerationReservationState {
    Reserved,
    NativeServiceDisabled,
    GenerationExhausted,
}

struct ReservedGenerationRecord {
    module: Atom,
    record: Arc<GenerationRecord>,
}

struct GenerationReceiptRecord {
    module: Atom,
    record: Weak<GenerationRecord>,
}

struct PreparedStagedCommit {
    interception_module: String,
    vsn: Option<String>,
    opened_pending_resource_types: bool,
}

// Interpreter callable-generation authority.

/// The lifecycle of one code-server-owned callable generation slot.
///
/// This is maintainer observation only. It grants neither the retained module
/// nor a lease.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallableGenerationLifecycle {
    /// New local and external fun calls may enter this current generation.
    Current,
    /// Local funs with this generation's logical identity may still enter.
    Old,
    /// A purge has closed new entry while process-code scanning is in flight.
    PurgePending,
    /// A hard purge claimed the exact old slot and may terminate holders.
    PurgeKilling,
    /// Hard purge is terminal, but admitted holders still drain the old slot.
    PurgeRetiring,
}

/// Detached observation of one code-server-owned callable generation.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallableGenerationSnapshot {
    /// Code server that minted this generation.
    pub code_server: NonZeroU64,
    /// Nonwrapping staged-generation identity.
    pub generation: NonZeroU64,
    /// Current, old, pending, killing, or retiring lifecycle projection.
    pub lifecycle: CallableGenerationLifecycle,
    /// Activations that currently retain a lease.
    pub live_leases: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CallableGenerationIdentity {
    code_server: NonZeroU64,
    generation: NonZeroU64,
}

/// Immutable owner of one exact callable module generation.
///
/// The code server retains the registry Arc. Each admitted activation receives
/// one additional Arc inside [`CallableGenerationLease`]. A raw module owner,
/// module name, or digest cannot reconstruct this record.
struct CallableGenerationRecord {
    identity: CallableGenerationIdentity,
    module: Arc<DreamModule>,
}

impl std::fmt::Debug for CallableGenerationRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallableGenerationRecord")
            .field("module", &self.module.name)
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

/// One exact callable generation's admission of one activation.
///
/// The lease is move-only and never exposes its generation record or registry
/// owner. Its module projection is borrowed for interpreter dispatch. The
/// projection does not grant a callable lease, and a source guard keeps it out
/// of raw-owner construction and caches.
#[doc(hidden)]
#[must_use = "an admitted activation must retain its callable-generation lease"]
pub struct CallableGenerationLease {
    record: Arc<CallableGenerationRecord>,
}

impl CallableGenerationLease {
    /// Borrow the exact module this activation may execute.
    pub fn module(&self) -> &DreamModule {
        &self.record.module
    }
}

impl std::fmt::Debug for CallableGenerationLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallableGenerationLease")
            .field("module", &self.record.module.name)
            .finish_non_exhaustive()
    }
}

/// Move-only identity used solely to scan process holders for one old module.
///
/// The retained module owner and generation identity are private. Callers can
/// only compare Direct module identity or a callable lease, so this CPC bridge
/// cannot mint execution authority, expose an `Arc`, or become a module cache.
#[doc(hidden)]
pub struct OldCodeScanIdentity {
    identity: CallableGenerationIdentity,
    module: Arc<DreamModule>,
}

impl OldCodeScanIdentity {
    /// Whether a Direct holder names the exact old module object.
    pub fn matches_direct_module(&self, module: &DreamModule) -> bool {
        std::ptr::eq(self.module.as_ref(), module)
    }

    /// Whether `lease` belongs to this exact code server and generation.
    pub fn matches_callable_lease(&self, lease: &CallableGenerationLease) -> bool {
        self.identity == lease.record.identity
    }
}

impl std::fmt::Debug for OldCodeScanIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OldCodeScanIdentity")
            .field("module", &self.module.name)
            .finish_non_exhaustive()
    }
}

/// Result of resolving one local closure through the code-server registry.
#[doc(hidden)]
#[derive(Debug)]
pub enum CallableGenerationAdmission {
    /// The exact current or old generation admitted this activation.
    Callable(CallableGenerationLease),
    /// Purge scan closed old-generation entry; suspend and retry after wakeup.
    Pending(CallableGenerationRetry),
    /// A current module exists but neither callable generation owns this fun.
    Unloaded,
    /// The defining module has no current generation.
    NoModule,
}

/// Terminal result observed by a fun call suspended on a pending purge.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallablePurgeResolution {
    /// Soft purge aborted; retry may enter the restored old generation.
    Aborted,
    /// Purge completed; retry must resolve again and cannot enter the old slot.
    Completed,
}

/// Wakeable retry proof returned instead of a lease during pending purge.
///
/// It owns no module or callable record.
#[doc(hidden)]
#[derive(Debug)]
pub struct CallableGenerationRetry {
    resolution: tokio::sync::watch::Receiver<Option<CallablePurgeResolution>>,
    control: Arc<CallablePurgeControl>,
}

impl CallableGenerationRetry {
    /// Wait until the purge aborts or completes.
    pub async fn wait(mut self) -> CallablePurgeResolution {
        loop {
            if let Some(resolution) = *self.resolution.borrow_and_update() {
                return resolution;
            }
            if self.resolution.changed().await.is_err() {
                // The sender lives in the pending registry slot and always
                // publishes a terminal value before leaving it.
                return CallablePurgeResolution::Completed;
            }
        }
    }

    /// Observe an already-published terminal without consuming the retry.
    #[doc(hidden)]
    pub fn current_resolution(&self) -> Option<CallablePurgeResolution> {
        *self.resolution.borrow()
    }

    /// Wake `notify` when this exact purge attempt becomes terminal.
    #[doc(hidden)]
    pub fn notify_on_resolution(&self, notify: Arc<tokio::sync::Notify>) {
        self.control
            .resolution_waiters
            .lock()
            .expect("callable purge waiters are not poisoned")
            .push(Arc::downgrade(&notify));
        if self.control.current().is_some() {
            notify.notify_one();
        }
    }
}

/// Exact non-cloneable token for one old-generation purge attempt.
#[doc(hidden)]
#[derive(Debug)]
pub struct CallablePurgeToken {
    module: Atom,
    code_server: NonZeroU64,
    generation: NonZeroU64,
    attempt: NonZeroU64,
    control: Arc<CallablePurgeControl>,
}

impl CallablePurgeToken {
    /// Whether this token names the module argument of a terminal purge call.
    #[doc(hidden)]
    pub fn matches_module(&self, module: &Atom) -> bool {
        &self.module == module
    }
}

impl Drop for CallablePurgeToken {
    fn drop(&mut self) {
        if !self.control.resolve(CallablePurgeResolution::Aborted) {
            // Once hard purge claims the slot, reopening admission would let a
            // new activation enter after holders may already have been killed.
            // Abandonment therefore closes logically. A later code-server
            // mutation clears the physical old slot only after every admitted
            // lease has drained.
            self.control.resolve(CallablePurgeResolution::Completed);
        }
    }
}

/// Result of preparing an old generation for purge.
#[doc(hidden)]
#[derive(Debug)]
pub enum PrepareCallablePurge {
    /// The module has no old generation.
    NoOldGeneration,
    /// Another purge attempt already closed entry to this old generation.
    AlreadyPending(CallableGenerationRetry),
    /// Another hard purge already claimed this old generation.
    AlreadyKilling(CallableGenerationRetry),
    /// This server exhausted its nonwrapping purge-attempt identity space.
    AttemptIdentityExhausted,
    /// New old-generation fun entry is closed until this attempt terminates.
    Prepared(CallablePurgeToken),
}

/// Why an old-generation purge token could not drive a terminal transition.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CallablePurgeTokenError {
    /// The token was issued by another CodeServer.
    #[error("the callable purge token belongs to another code server")]
    ForeignCodeServer,
    /// The old slot no longer carries this exact generation and purge attempt.
    #[error("the callable purge token is stale")]
    Stale,
}

#[derive(Debug)]
enum CallableOldGeneration {
    Old(Arc<CallableGenerationRecord>),
    PurgePending {
        record: Arc<CallableGenerationRecord>,
        attempt: NonZeroU64,
        control: Arc<CallablePurgeControl>,
    },
    PurgeKilling {
        record: Arc<CallableGenerationRecord>,
        attempt: NonZeroU64,
        control: Arc<CallablePurgeControl>,
    },
}

const CALLABLE_PURGE_PENDING: u8 = 0;
const CALLABLE_PURGE_KILLING: u8 = 1;
const CALLABLE_PURGE_ABORTED: u8 = 2;
const CALLABLE_PURGE_COMPLETED: u8 = 3;

#[derive(Debug)]
struct CallablePurgeControl {
    state: AtomicU8,
    resolution: tokio::sync::watch::Sender<Option<CallablePurgeResolution>>,
    resolution_waiters: Mutex<Vec<Weak<tokio::sync::Notify>>>,
}

impl CallablePurgeControl {
    fn new() -> Self {
        let (resolution, _) = tokio::sync::watch::channel(None);
        Self {
            state: AtomicU8::new(CALLABLE_PURGE_PENDING),
            resolution,
            resolution_waiters: Mutex::new(Vec::new()),
        }
    }

    fn current(&self) -> Option<CallablePurgeResolution> {
        match self.state.load(Ordering::Acquire) {
            CALLABLE_PURGE_PENDING | CALLABLE_PURGE_KILLING => None,
            CALLABLE_PURGE_ABORTED => Some(CallablePurgeResolution::Aborted),
            CALLABLE_PURGE_COMPLETED => Some(CallablePurgeResolution::Completed),
            _ => unreachable!("the private callable purge state is closed"),
        }
    }

    fn resolve(&self, resolution: CallablePurgeResolution) -> bool {
        let terminal = match resolution {
            CallablePurgeResolution::Aborted => CALLABLE_PURGE_ABORTED,
            CallablePurgeResolution::Completed => CALLABLE_PURGE_COMPLETED,
        };
        let transitioned = match resolution {
            CallablePurgeResolution::Aborted => self
                .state
                .compare_exchange(
                    CALLABLE_PURGE_PENDING,
                    terminal,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok(),
            CallablePurgeResolution::Completed => {
                let mut state = self.state.load(Ordering::Acquire);
                loop {
                    if !matches!(state, CALLABLE_PURGE_PENDING | CALLABLE_PURGE_KILLING) {
                        break false;
                    }
                    match self.state.compare_exchange(
                        state,
                        terminal,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => break true,
                        Err(actual) => state = actual,
                    }
                }
            }
        };
        if !transitioned {
            return false;
        }
        self.resolution.send_replace(Some(resolution));
        self.resolution_waiters
            .lock()
            .expect("callable purge waiters are not poisoned")
            .retain(|waiter| {
                let Some(waiter) = waiter.upgrade() else {
                    return false;
                };
                waiter.notify_one();
                true
            });
        true
    }

    fn claim_killing(&self) -> bool {
        self.state
            .compare_exchange(
                CALLABLE_PURGE_PENDING,
                CALLABLE_PURGE_KILLING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
}

impl CallableOldGeneration {
    fn record(&self) -> &Arc<CallableGenerationRecord> {
        match self {
            Self::Old(record)
            | Self::PurgePending { record, .. }
            | Self::PurgeKilling { record, .. } => record,
        }
    }

    fn lifecycle(&self) -> CallableGenerationLifecycle {
        match self {
            Self::Old(_) => CallableGenerationLifecycle::Old,
            Self::PurgePending { control, .. }
                if control.current() == Some(CallablePurgeResolution::Aborted) =>
            {
                CallableGenerationLifecycle::Old
            }
            Self::PurgePending { .. } => CallableGenerationLifecycle::PurgePending,
            Self::PurgeKilling { control, .. }
                if control.current() == Some(CallablePurgeResolution::Completed) =>
            {
                CallableGenerationLifecycle::PurgeRetiring
            }
            Self::PurgeKilling { .. } => CallableGenerationLifecycle::PurgeKilling,
        }
    }

    fn is_retiring(&self) -> bool {
        matches!(
            self,
            Self::PurgeKilling { control, .. }
                if control.current() == Some(CallablePurgeResolution::Completed)
        )
    }

    fn has_live_leases(&self) -> bool {
        Arc::strong_count(self.record()) > 1
    }

    fn is_logically_resident(&self) -> bool {
        !self.is_retiring() || self.has_live_leases()
    }

    fn restore_to_current(self) -> Arc<CallableGenerationRecord> {
        match self {
            Self::Old(record) => record,
            Self::PurgePending {
                record, control, ..
            } => {
                control.resolve(CallablePurgeResolution::Aborted);
                record
            }
            Self::PurgeKilling { .. } => {
                unreachable!("a claimed hard purge cannot restore old code to current")
            }
        }
    }
}

/// Exact non-cloneable receipt retained from code-server commit through the
/// scheduler's dispatch, generation, and epoch publication steps.
///
/// The code server owns every prepared record in its exact module slot; the
/// receipt carries only weak one-shot references, so it cannot pin a torn-down
/// server. Dropping the receipt terminalizes each still-prepared record without
/// changing the already committed interpreter generation. Only
/// [`CodeServer::finish_generation_publication`] can consume it into durable
/// seals, and that operation first validates the complete batch before
/// installing any member.
#[doc(hidden)]
#[must_use = "dropping the receipt leaves the committed generation native-incapable"]
pub struct GenerationCommitReceipt {
    code_server_id: u64,
    state: GenerationReservationState,
    records: Vec<GenerationReceiptRecord>,
}

impl std::fmt::Debug for GenerationCommitReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GenerationCommitReceipt")
            .field("state", &self.state)
            .field("generations", &self.records.len())
            .finish_non_exhaustive()
    }
}

impl Drop for GenerationCommitReceipt {
    fn drop(&mut self) {
        for prepared in &self.records {
            if let Some(record) = prepared.record.upgrade() {
                record.abandon_prepared();
            }
        }
    }
}

/// Typed result of consuming one exact postcommit generation receipt.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationSealCompletion {
    /// Every reserved generation was sealed as one all-or-none batch.
    Sealed {
        /// Number of exact generation records installed.
        generations: usize,
    },
    /// This VM has no native-code service and therefore mints no seals.
    NativeServiceDisabled,
    /// Native generation identity was exhausted before interpreter mutation.
    GenerationExhausted,
}

/// An exact postcommit receipt could not be consumed.
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum GenerationSealError {
    /// The receipt belongs to another code server.
    #[error("generation commit receipt belongs to another code server")]
    ForeignReceipt,
    /// A committed generation changed before the complete publication point.
    #[error("committed generation for module {module} changed before sealing")]
    StaleGeneration {
        /// Module whose exact current generation no longer matches.
        module: Atom,
    },
    /// One batch named the same module more than once.
    #[error("generation publication batch contains duplicate module {module}")]
    DuplicateModule {
        /// Duplicated module name.
        module: Atom,
    },
}

/// A publication-aware staged commit could not complete.
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum GenerationCommitError {
    /// Ordinary staged-candidate validation or NIF publication failed.
    #[error(transparent)]
    Pending(#[from] PendingModuleError),
    /// One atomic batch named the same staged module more than once.
    #[error("generation publication batch contains duplicate module {module}")]
    DuplicateModule {
        /// Duplicated module name.
        module: Atom,
    },
}

// ---------------------------------------------------------------------------
// ModuleEntry
// ---------------------------------------------------------------------------

/// A registered module's callable generations and pending candidate.
///
/// At most one `curr` and one `old` may exist simultaneously.
/// The `Arc<DreamModule>` allows the code server and the interpreter
/// to share a reference without copying.
#[derive(Debug)]
pub struct ModuleEntry {
    /// The module name atom.
    pub name: Atom,
    /// Current (active) generation.
    pub curr: Option<Arc<DreamModule>>,
    /// Old generation awaiting purge.
    pub old: Option<Arc<DreamModule>>,
    /// Durable format metadata for `curr`.
    ///
    /// Symmetric with `curr`: updated in step with `curr` on every load/upgrade.
    pub info: Option<LoadedModuleInfo>,
    /// Durable format metadata for `old`.
    ///
    /// Symmetric with `old`: set when `curr` is promoted to `old`, cleared when
    /// `old` is purged, and restored to `info` on rollback.
    pub info_old: Option<LoadedModuleInfo>,
    /// The loaded-from filename for the current generation.
    ///
    /// Used by `code:is_loaded/1` to return the OTP-shaped `{file, Filename}`
    /// shape. `None` for modules with no recorded filename (boot-preloaded
    /// modules), which surface as `preloaded`.
    ///
    /// OTP stores this in the module database as `{Mod, File}` where `File` is
    /// the absolute path (a charlist), or an atom such as `preloaded` or
    /// `cover_compiled`. The [`LoadedFilename`] variant preserves the term type
    /// so `code:which/1` returns a charlist for paths and an atom for atoms.
    pub source_path: Option<LoadedFilename>,
    /// The loaded-from filename recorded for the `old` generation.
    ///
    /// Symmetric with `source_path` the way `info_old` is symmetric with
    /// `info`: set when `curr` is promoted to `old` (carrying that generation's
    /// recorded filename), cleared when `old` is purged, and restored to
    /// `source_path` on a rollback (`on_load` Keep=false or `rollback_to_old`).
    /// Without this, a rolled-back module reports the newer filename through
    /// `code:is_loaded/1` while running the older code, so the active
    /// generation and the reported filename diverge.
    pub source_path_old: Option<LoadedFilename>,
    /// Module-keyed Rustler registration loaded for `curr`.
    nif: Option<ModuleNifBinding>,
    /// Module-keyed Rustler registration loaded for `old`.
    nif_old: Option<ModuleNifBinding>,
    /// Exact code-server-owned native record for `curr`, including a prepared
    /// record whose sole receipt has not reached the postcommit seal point.
    native_generation_record: Option<Arc<GenerationRecord>>,
    /// Exact native record retained with `old`.
    native_generation_record_old: Option<Arc<GenerationRecord>>,
    /// Sole unissued native generation capability for `curr`, when this VM
    /// has a native-code service and the complete publication transaction
    /// reached its postcommit seal point.
    native_generation: Option<CommittedGenerationSeal>,
    /// Native generation capability retained with the exact `old` module.
    native_generation_old: Option<CommittedGenerationSeal>,
    /// Sole callable authority for the exact `curr` generation.
    ///
    /// Unlike the native seal this exists in every VM, including one with no
    /// native-code service: interpreter execution is what it admits. It is
    /// moved, never re-minted, when the generation changes slot, and
    /// dropping it retires the generation, so an entry or code server that
    /// goes away cannot leave callable authority behind.
    callable: Option<Arc<CallableGenerationRecord>>,
    /// Callable authority retained with the exact `old` module.
    callable_old: Option<CallableOldGeneration>,
    /// Candidate generation awaiting an `on_load` decision.
    ///
    /// Kept private so callers cannot publish or discard a candidate without
    /// using the code server's stage/commit/abort transaction.
    pending: Option<PendingModule>,
}

impl ModuleEntry {
    fn new(name: Atom) -> Self {
        Self {
            name,
            curr: None,
            old: None,
            info: None,
            info_old: None,
            source_path: None,
            source_path_old: None,
            nif: None,
            nif_old: None,
            native_generation_record: None,
            native_generation_record_old: None,
            native_generation: None,
            native_generation_old: None,
            callable: None,
            callable_old: None,
            pending: None,
        }
    }

    fn has_generation(&self) -> bool {
        self.curr.is_some() || self.old.is_some() || self.pending.is_some()
    }

    /// Each callable record names exactly the generation in its own slot.
    ///
    /// Debug-only and cheap: a slot that drifted out of step with its owner
    /// would let one generation's retirement close another's authority, which
    /// is the one way this bookkeeping can go wrong silently.
    fn debug_assert_callable_pairing(&self) {
        debug_assert!(
            self.callable.as_ref().is_none_or(|record| self
                .curr
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &record.module))),
            "the current callable record must name the current generation"
        );
        debug_assert!(
            self.callable_old.as_ref().is_none_or(|generation| self
                .old
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &generation.record().module))),
            "the old callable record must name the old generation"
        );
    }
}

/// Module-keyed native state attached to one exact code generation.
#[derive(Debug, Clone)]
enum ModuleNifBinding {
    /// A callback is running without the code-server lock.
    Loading { attempt_id: u64 },
    /// Registration committed for this generation.
    Loaded {
        resources: Arc<dreamvm_resources::NativeResourceSet>,
        searchable: bool,
    },
}

impl ModuleNifBinding {
    fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    fn publish_resource_types(
        &mut self,
    ) -> Result<bool, dreamvm_resources::NativeResourceOpenError> {
        if let Self::Loaded {
            resources,
            searchable,
        } = self
            && !*searchable
        {
            resources.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)?;
            *searchable = true;
            return Ok(true);
        }
        Ok(false)
    }

    fn unlink_resource_types(&mut self) {
        if let Self::Loaded {
            resources,
            searchable,
        } = self
            && *searchable
        {
            resources.unlink_resource_types();
            *searchable = false;
        }
    }
}

enum ModuleNifLoadTarget {
    Pending { generation: NonZeroU64 },
    Current { module: Arc<DreamModule> },
}

/// Exclusive authority to finalize one module-generation NIF load attempt.
///
/// The token is non-`Clone` and scoped to its code server, exact generation,
/// and monotonic attempt. A callback runs without the registry lock; this token
/// prevents a late result from publishing into a replacement generation.
///
/// Rustler compatibility seam. DREAM-native extensions are assembled through
/// basename-keyed interception and do not begin module-keyed NIF loads.
#[doc(hidden)]
#[must_use = "a begun module NIF load remains in-flight until finalized"]
pub struct ModuleNifLoadAttempt {
    module: Atom,
    code_server_id: u64,
    attempt_id: u64,
    target: ModuleNifLoadTarget,
    interception: &'static crate::nif_interception::ModuleNifInterception,
}

impl ModuleNifLoadAttempt {
    /// BEAM module whose exact generation this attempt targets.
    pub fn module(&self) -> &'static str {
        self.interception.module
    }

    /// Linked native crate that owns the registration inventory.
    pub fn native_impl(&self) -> &'static str {
        self.interception.native_impl
    }

    /// Optional Rustler load callback for this declaration.
    pub fn load_callback(&self) -> Option<crate::nif_interception::ModuleNifLoadCallback> {
        self.interception.load
    }
}

impl std::fmt::Debug for ModuleNifLoadAttempt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModuleNifLoadAttempt")
            .field("module", &self.module)
            .field("attempt_id", &self.attempt_id)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// LoadResult
// ---------------------------------------------------------------------------

/// Outcome of loading a module into the code server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadResult {
    /// Module loaded as `curr`; no previous generation existed.
    Loaded,
    /// Module upgraded: previous `curr` promoted to `old`.
    ///
    /// The caller should consider running `soft_purge` on the old version
    /// when the old generation is no longer needed.
    Upgraded,
    /// Immediate load rejected because both callable generations or a pending
    /// candidate already occupy the available slots.
    ///
    /// OTP's occupied-old case is `{error, not_purged}`. The compatibility API
    /// uses the same result while a staged transaction is in progress.
    NotPurged,
}

/// Why [`CodeServer::stage_module`] rejected a candidate.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum StageModuleError {
    /// The module is loaded and carries OTP's sticky flag.
    #[error("module {module} resides in a sticky directory")]
    StickyDirectory {
        /// Loaded module whose sticky flag rejects replacement.
        module: Atom,
    },
    /// The old generation is still resident and must be purged first.
    #[error("old generation for module {module} has not been purged")]
    NotPurged {
        /// Module whose current and old callable slots are both occupied.
        module: Atom,
    },
    /// Another candidate is already awaiting an `on_load` decision.
    #[error("module {module} already has a pending candidate")]
    PendingCandidate {
        /// Module whose pending slot is occupied.
        module: Atom,
    },
    /// This code server has issued every candidate generation.
    #[error("staged-candidate generation space is exhausted for module {module}")]
    GenerationExhausted {
        /// Module that could otherwise have staged a candidate.
        module: Atom,
    },
}

/// Exact pre-stage state for canonical `code:load_binary/3`.
///
/// This classifier exists so only the ordinary two-callable-slot case enters
/// OTP's destructive auto-purge protocol. A pending candidate and an
/// irreversible retiring generation remain distinct typed failures.
#[doc(hidden)]
#[derive(Debug)]
pub enum LoadBinaryStageState {
    /// The candidate may proceed to sticky validation and staging.
    Ready,
    /// Current and ordinary old generations occupy both callable slots.
    OccupiedOld,
    /// Another candidate is awaiting its `on_load` decision.
    PendingCandidate,
    /// Another pre-claim purge attempt currently owns the old generation.
    PurgePending(CallableGenerationRetry),
    /// Another hard purge has irreversibly claimed the old generation.
    PurgeKilling(CallableGenerationRetry),
    /// A claimed purge completed, but admitted leases still retain old code.
    PurgeRetiring,
}

/// A staged-module token could not finalize its candidate.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum PendingModuleError {
    /// The module no longer has any staged candidate.
    #[error("module {module} has no pending candidate")]
    NoCandidate {
        /// Module with no staged candidate.
        module: Atom,
    },
    /// The token belongs to another code server or an earlier candidate.
    #[error("staged-candidate token for module {module} is stale")]
    StaleCandidate {
        /// Module whose current candidate the token does not own.
        module: Atom,
    },
    /// The candidate is still running its NIF initialization callback.
    #[error("module {module} has a NIF load callback in flight")]
    NifLoadInFlight {
        /// Candidate that cannot commit until initialization finalizes.
        module: Atom,
    },
    /// The candidate's resource types could not enter the VM table.
    #[error("candidate for module {module} could not publish resource types: {source}")]
    ResourceType {
        /// Module whose candidate could not publish.
        module: Atom,
        /// Exact VM-local CREATE conflict.
        source: dreamvm_resources::NativeResourceOpenError,
    },
}

// ---------------------------------------------------------------------------
// RollbackResult
// ---------------------------------------------------------------------------

/// Outcome of [`CodeServer::rollback_to_old`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackResult {
    /// An `old` generation existed and was re-promoted to `curr`. The current
    /// (rolled-back) version was discarded.
    RolledBack,
    /// No `old` generation existed to roll back to (fresh first load, or the
    /// old generation was already purged). Nothing was changed; the caller must
    /// treat this as a failed rollback rather than silently proceeding.
    NoPriorGeneration,
    /// A hard purge has claimed the old generation and may have killed holders.
    /// Rollback cannot reopen or promote that generation.
    PurgeInProgress,
}

/// Outcome of loading a linked, module-keyed Rustler registration.
///
/// The code server returns typed lifecycle state and leaves construction of
/// OTP-shaped terms to the interpreter boundary.
/// DREAM-native extensions use basename-keyed interception instead of this
/// compatibility result.
#[doc(hidden)]
pub enum ModuleNifLoadResult {
    /// The calling module has no module-keyed interception declaration.
    NotIntercepted,
    /// The exact generation was marked in-flight; run initialization and
    /// finalize the enclosed token.
    Started(ModuleNifLoadAttempt),
    /// The target generation already has the registration attached.
    Reload,
    /// A predecessor generation has a registration, but this Rustler surface
    /// has no upgrade callback.
    Upgrade,
    /// The call came from the old generation.
    OldCode,
    /// The module name is registered, but the executing module object is not
    /// any generation owned by this code server.
    UnknownGeneration,
    /// The declaration has no owned BIF, resource declaration, or callback.
    UnsupportedEmptyRegistration,
}

impl std::fmt::Debug for ModuleNifLoadResult {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Started(attempt) => formatter.debug_tuple("Started").field(attempt).finish(),
            Self::NotIntercepted => formatter.write_str("NotIntercepted"),
            Self::Reload => formatter.write_str("Reload"),
            Self::Upgrade => formatter.write_str("Upgrade"),
            Self::OldCode => formatter.write_str("OldCode"),
            Self::UnknownGeneration => formatter.write_str("UnknownGeneration"),
            Self::UnsupportedEmptyRegistration => {
                formatter.write_str("UnsupportedEmptyRegistration")
            }
        }
    }
}

impl PartialEq for ModuleNifLoadResult {
    fn eq(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Started(_), Self::Started(_))
                | (Self::NotIntercepted, Self::NotIntercepted)
                | (Self::Reload, Self::Reload)
                | (Self::Upgrade, Self::Upgrade)
                | (Self::OldCode, Self::OldCode)
                | (Self::UnknownGeneration, Self::UnknownGeneration)
                | (
                    Self::UnsupportedEmptyRegistration,
                    Self::UnsupportedEmptyRegistration
                )
        )
    }
}

impl Eq for ModuleNifLoadResult {}

/// A module NIF load could not publish its exact generation state.
///
/// Rustler compatibility seam for module-keyed `init!` load emulation.
/// DREAM-native extensions use basename-keyed interception.
#[doc(hidden)]
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum ModuleNifFinalizeError {
    /// The attempt no longer owns the generation slot it began against.
    #[error("module NIF load attempt for {module} is stale")]
    Stale {
        /// Module whose exact generation or attempt has changed.
        module: Atom,
    },
    /// CREATE found a resource type still searchable in this VM.
    #[error("module NIF load for {module} could not open its resource types: {source}")]
    ResourceType {
        /// Module whose resource registration failed.
        module: Atom,
        /// Exact VM-local resource-table conflict.
        source: dreamvm_resources::NativeResourceOpenError,
    },
}

/// Outcome of moving a module's current generation to old.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteResult {
    /// No current generation is loaded.
    NotLoaded,
    /// An old generation already occupies the slot and must be purged first.
    OldOccupied,
    /// The current generation has a NIF load callback in flight.
    NifLoadInFlight,
    /// The complete current generation moved to old.
    Deleted,
}

// ---------------------------------------------------------------------------
// EnsureLoaded
// ---------------------------------------------------------------------------

/// Outcome of [`CodeServer::ensure_loaded`].
///
/// OTP's `code:ensure_loaded/1` returns `{module, Module}` whether the module
/// was already loaded or freshly loaded; DREAM distinguishes the two for
/// observability while preserving the "module is now loaded" post-condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnsureLoaded {
    /// The module was already loaded; no disk resolution was performed.
    ///
    /// OTP's `code:ensure_loaded/1` short-circuits when `is_loaded/1` is true.
    AlreadyLoaded,
    /// The module was resolved on the code path and lazily loaded from disk.
    Loaded,
}

// ---------------------------------------------------------------------------
// CodeServerError
// ---------------------------------------------------------------------------

/// Errors produced by `CodeServer` operations.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum CodeServerError {
    /// No module with this name is registered.
    #[error("module not found: {0}")]
    ModuleNotFound(String),

    /// Attempted to soft_purge a module that has running consumers.
    ///
    /// OTP's `code:soft_purge/1` returns `false` in this case (not an error;
    /// surfaced here for result-type symmetry in the internal API).
    #[error("soft purge failed: processes are still running old code for module {0}")]
    SoftPurgeFailed(String),

    /// The on_load hook returned a non-ok value.
    #[error("on_load hook for module {module} returned: {reason}")]
    OnLoadFailed {
        /// Module name.
        module: String,
        /// The non-ok reason returned by the hook.
        reason: String,
    },

    /// Boot script parse or interpretation error.
    #[error("boot script error: {0}")]
    BootScript(String),

    /// `code:ensure_loaded/1` could not find `<module>.beam` on the code path.
    ///
    /// OTP's `code:ensure_loaded/1` returns `{error, nofile}` when `which/1`
    /// resolves to `non_existing`.
    #[error("no .beam file for module {0} on the code path")]
    NoFile(String),

    /// Reading a filesystem or archive source on the code path failed.
    #[error("source read error for module {module}: {source}")]
    SourceRead {
        /// Module name being resolved.
        module: String,
        /// Inspectable source, path, archive entry, and failure category.
        source: ModuleReadError,
    },

    /// The resolved `.beam` bytes failed loader parsing.
    #[error("BEAM parse error for module {module}: {detail}")]
    Parse {
        /// Module name being resolved.
        module: String,
        /// The loader's diagnostic.
        detail: String,
    },

    /// IR lowering of the parsed module failed (unsupported opcode etc.).
    #[error("IR lowering error for module {module}: {detail}")]
    Lower {
        /// Module name being resolved.
        module: String,
        /// The caller-supplied lowerer's diagnostic.
        detail: String,
    },
}

// ---------------------------------------------------------------------------
// ModuleSnapshot -- plain-data crashdump snapshot of one module
// ---------------------------------------------------------------------------

/// A plain-data snapshot of a single loaded module for crashdump capture.
///
/// Produced by [`CodeServer::module_snapshot`] and converted to
/// `dreamvm_logging::crashdump::ModuleInfo` at the capture site. Kept in this
/// crate (rather than `dreamvm-logging`) so it can read `CodeServer` state
/// directly without a cross-dependency.
///
/// Mirrors the `=mod:<name>` section in an OTP `erl_crash.dump`, which carries
/// "Current size" and "Old size" in bytes.
#[derive(Debug, Clone)]
pub struct ModuleSnapshot {
    /// Module name atom string.
    pub name: String,
    /// Approximate current-generation code size in bytes, if loaded.
    ///
    /// Estimated as `instruction_count * size_of::<usize>()` (each IR
    /// instruction is one machine word on the 64-bit host).  An exact
    /// byte count would require retaining the raw `.beam` chunk length
    /// through the loader; this approximation gives operators a meaningful
    /// relative-size signal.
    pub current_size_bytes: Option<u64>,
    /// Approximate old-generation code size in bytes, if an old generation
    /// is present (awaiting purge).
    pub old_size_bytes: Option<u64>,
}

// ---------------------------------------------------------------------------
// CodeServer
// ---------------------------------------------------------------------------

static NEXT_CODE_SERVER_ID: AtomicU64 = AtomicU64::new(1);

/// The DREAM code server: current/old module registry with pending candidates.
///
/// # Concurrency
///
/// `CodeServer` itself carries no interior mutability or locking: it is a plain
/// `HashMap<Atom, ModuleEntry>` whose generations pair `Arc<DreamModule>` with
/// small [`LoadedModuleInfo`] values. Under the multi-scheduler runtime the
/// scheduler threads share one instance as `Arc<Mutex<CodeServer>>` on the
/// shared environment, and the mutex serialises every load, purge, rollback,
/// and finish-after-on-load, matching OTP's global staging model where code
/// loading flips a single active code index. The mutex is held only for the
/// operation, never across a scheduler slot.
///
/// Ordinary MFA dispatch resolves through a per-slot module-table snapshot; a
/// load or reload installs into that table with a copy-on-write swap. Local and
/// external fun entry instead locks the code server briefly to admit the exact
/// current or old generation and move a lease into the interpreter activation.
/// That lease stays in the structural execution owner across frames, higher-
/// order continuations, catches, and suspension. Purge admission and terminal
/// transitions use the same registry mutex, so no scan can race a new old-fun
/// activation through the pending window.
pub struct CodeServer {
    /// Map from module name atom to entry (current + old + pending).
    modules: HashMap<Atom, ModuleEntry>,

    /// Opaque resource identity shared by generations committed in this VM.
    ///
    /// Native allocations retain their exact generation set while this token
    /// distinguishes otherwise-identical registrations in another VM hosted
    /// by the same process.
    native_resource_domain: Arc<dreamvm_resources::NativeResourceDomain>,

    /// Identity that prevents a token minted by another VM's code server from
    /// finalizing this server's candidate.
    code_server_id: u64,

    /// Nonwrapping candidate generation within this code server.
    candidate_generation: CandidateGenerationCursor,

    /// Monotonic identity for callbacks that temporarily release this lock.
    next_module_nif_attempt: u64,

    /// Nonwrapping identity for old-generation purge attempts.
    callable_purge_attempt: CandidateGenerationCursor,

    /// Exact construction pairing for this VM's optional native-code service.
    ///
    /// `None` means this interpreter-only code server can never reserve or
    /// mint a committed-generation seal.
    native_generation_authority: Option<Arc<NativeGenerationAuthority>>,

    /// Next nonzero committed-generation identity reserved by this server.
    /// Exhaustion disables later native seals without invalidating interpreter
    /// publication; the counter never wraps or reuses an abandoned identity.
    next_native_generation: u64,

    /// The set of modules flagged sticky.
    ///
    /// OTP tracks stickiness per module as `{{sticky, M}, true}` records
    /// inserted by `code:stick_dir/1` (one per `.beam` in the directory) and
    /// removed by `code:unstick_dir/1`. A loaded module in a sticky directory
    /// cannot be reloaded by an ordinary `code:load_*` without an explicit
    /// unstick (the OTP kernel ships the preloaded and kernel/stdlib dirs
    /// sticky). DREAM mirrors the per-module flag here; `is_sticky/1` is
    /// `module_loaded(M) andalso flag_set(M)`.
    sticky_modules: HashSet<Atom>,

    /// Modules that are known to be preloaded in ERTS (their bytecode is
    /// embedded in the VM, not loaded from disk).
    ///
    /// OTP's `code:is_loaded/1` returns `{file, preloaded}` for these modules.
    /// In DREAM, their BIFs are dispatched natively and their Erlang wrapper
    /// bytecode is lowered lazily, so they are not initially registered via
    /// `load_module/2`. The `preloaded_set` lets `is_loaded/1` and
    /// `all_loaded/0` report them correctly; the scheduler separately seeds
    /// their decoded exports for `function_exported/3`.
    ///
    /// Populated at startup by the scheduler when the OTP root is discovered
    /// (the ERTS preloaded module list is fixed at compile time per OTP
    /// version).
    preloaded_set: HashSet<Atom>,

    /// The native NIF-package interceptions observed at load, keyed by package
    /// (`crate::nif_interception::NifInterception::package`).
    ///
    /// Populated when an intercepted module's `.beam` commits: the
    /// interception is announced once and recorded here for introspection via
    /// [`CodeServer::observed_nif_interceptions`].
    observed_nif_interceptions: HashSet<&'static str>,
}

impl CodeServer {
    /// This code server's identity as it is stamped onto every generation it
    /// publishes.
    ///
    /// `NEXT_CODE_SERVER_ID` starts at one, so the identity is always nonzero.
    fn code_server_identity(&self) -> NonZeroU64 {
        NonZeroU64::new(self.code_server_id).expect("code server ids start at one")
    }

    /// Create an empty code server.
    ///
    /// # Panics
    ///
    /// Panics when `nif_interception::validate` rejects the
    /// binary's link-time NIF interception registry: a duplicate or missing
    /// function descriptor, a `#[bif]` in an intercepted module omitted from
    /// its declared surface, or two interceptions claiming the same module.
    /// These are linked-application configuration errors fixed at compile
    /// time, not conditions an ordinary caller of `new()` can trigger or
    /// recover from at runtime.
    pub fn new() -> Self {
        Self::new_inner(None)
    }

    /// Create one code server paired to the exact native-code service owner
    /// from the same VM construction.
    ///
    /// The one-shot grant prevents two code servers from authenticating as the
    /// same service. The resulting witness remains private to generation
    /// records and exposes no semantic VM identity.
    #[doc(hidden)]
    pub fn new_with_native_code(grant: dreamvm_native_code::NativeCodeCodeServerGrant) -> Self {
        Self::new_inner(Some(Arc::new(NativeGenerationAuthority {
            _service: grant.into_witness(),
        })))
    }

    fn new_inner(native_generation_authority: Option<Arc<NativeGenerationAuthority>>) -> Self {
        crate::nif_interception::validate().expect("invalid link-time NIF interception registry");
        Self {
            modules: HashMap::new(),
            native_resource_domain: Arc::new(dreamvm_resources::NativeResourceDomain::new()),
            code_server_id: NEXT_CODE_SERVER_ID
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                    current.checked_add(1)
                })
                .expect("code server identity space exhausted"),
            candidate_generation: CandidateGenerationCursor::new(),
            next_module_nif_attempt: 1,
            callable_purge_attempt: CandidateGenerationCursor::new(),
            native_generation_authority,
            next_native_generation: 1,
            sticky_modules: HashSet::new(),
            preloaded_set: HashSet::new(),
            observed_nif_interceptions: HashSet::new(),
        }
    }

    /// VM-local Rustler resource domain driven by scheduler auxiliary work.
    #[doc(hidden)]
    pub fn native_resource_domain(&self) -> Arc<dreamvm_resources::NativeResourceDomain> {
        Arc::clone(&self.native_resource_domain)
    }

    fn validate_staged_publication_token(
        &self,
        token: &StagedModuleToken,
    ) -> Result<Arc<DreamModule>, PendingModuleError> {
        if token.code_server_id != self.code_server_id {
            return Err(PendingModuleError::StaleCandidate {
                module: token.module.clone(),
            });
        }
        let pending = self
            .modules
            .get(&token.module)
            .and_then(|entry| entry.pending.as_ref())
            .ok_or_else(|| PendingModuleError::NoCandidate {
                module: token.module.clone(),
            })?;
        if pending.generation != token.generation {
            return Err(PendingModuleError::StaleCandidate {
                module: token.module.clone(),
            });
        }
        if pending
            .nif
            .as_ref()
            .is_some_and(ModuleNifBinding::is_loading)
        {
            return Err(PendingModuleError::NifLoadInFlight {
                module: token.module.clone(),
            });
        }
        Ok(Arc::clone(&pending.module))
    }

    fn prepare_staged_module_metadata(&self, token: &StagedModuleToken) -> PreparedStagedCommit {
        let pending = self
            .modules
            .get(&token.module)
            .and_then(|entry| entry.pending.as_ref())
            .expect("a validated publication token retains its candidate");
        debug_assert_eq!(pending.generation, token.generation);
        let interception_module = pending.info.name.as_str().to_owned();
        let vsn = crate::nif_interception::vsn_from_attributes(
            pending
                .module
                .metadata
                .attributes
                .as_ref()
                .map(|attributes| attributes.as_term()),
        );
        PreparedStagedCommit {
            interception_module,
            vsn,
            opened_pending_resource_types: false,
        }
    }

    fn publish_staged_module_resource_types(
        &mut self,
        token: &StagedModuleToken,
        prepared: &mut PreparedStagedCommit,
    ) -> Result<(), PendingModuleError> {
        let pending = self
            .modules
            .get_mut(&token.module)
            .and_then(|entry| entry.pending.as_mut())
            .expect("prepared publication metadata retains its candidate");
        debug_assert_eq!(pending.generation, token.generation);
        prepared.opened_pending_resource_types = match pending.nif.as_mut() {
            Some(nif) => {
                nif.publish_resource_types()
                    .map_err(|source| PendingModuleError::ResourceType {
                        module: token.module.clone(),
                        source,
                    })?
            }
            None => false,
        };
        Ok(())
    }

    fn roll_back_staged_commit_preparation(
        &mut self,
        token: &StagedModuleToken,
        prepared: &PreparedStagedCommit,
    ) {
        if !prepared.opened_pending_resource_types {
            return;
        }
        let Some(pending) = self
            .modules
            .get_mut(&token.module)
            .and_then(|entry| entry.pending.as_mut())
            .filter(|pending| pending.generation == token.generation)
        else {
            return;
        };
        if let Some(nif) = &mut pending.nif {
            nif.unlink_resource_types();
        }
    }

    fn abort_staged_module_ref(
        &mut self,
        token: &StagedModuleToken,
    ) -> Result<(), PendingModuleError> {
        let name = &token.module;
        if token.code_server_id != self.code_server_id {
            return Err(PendingModuleError::StaleCandidate {
                module: name.clone(),
            });
        }
        let remove_entry = {
            let entry =
                self.modules
                    .get_mut(name)
                    .ok_or_else(|| PendingModuleError::NoCandidate {
                        module: name.clone(),
                    })?;
            let pending =
                entry
                    .pending
                    .as_ref()
                    .ok_or_else(|| PendingModuleError::NoCandidate {
                        module: name.clone(),
                    })?;
            if pending.generation != token.generation {
                return Err(PendingModuleError::StaleCandidate {
                    module: name.clone(),
                });
            }
            let mut candidate = entry.pending.take().expect("candidate was just observed");
            if let Some(nif) = &mut candidate.nif {
                nif.unlink_resource_types();
            }
            !entry.has_generation()
        };
        if remove_entry {
            self.modules.remove(name);
        }
        Ok(())
    }

    fn terminalize_failed_publication_batch(&mut self, tokens: &[StagedModuleToken]) {
        for token in tokens {
            // An exact offered candidate has lost its sole token and therefore
            // must not remain pending. Foreign or stale tokens cannot remove a
            // newer candidate and are deliberately ignored here.
            let _ = self.abort_staged_module_ref(token);
        }
    }

    fn commit_prepared_staged_module(
        &mut self,
        token: StagedModuleToken,
        prepared: PreparedStagedCommit,
        native_record: Option<&Arc<GenerationRecord>>,
        started: Option<std::time::Instant>,
    ) -> LoadResult {
        let name = token.module;
        // The candidate ordinal this transaction consumed is also the exact
        // committed generation's ordinal: staging issues it once from a
        // nonwrapping cursor and never reuses it, so two loads of identical
        // bytes carry distinct callable identities.
        let generation = token.generation;
        let code_server = self.code_server_identity();
        let result = {
            let entry = self
                .modules
                .get_mut(&name)
                .expect("a prepared staged commit retains its module entry");
            let pending = entry
                .pending
                .as_ref()
                .expect("a prepared staged commit retains its candidate");
            assert_eq!(
                pending.generation, token.generation,
                "a prepared staged commit retains its exact candidate"
            );
            let candidate = entry.pending.take().expect("candidate was just observed");

            let result = if entry.curr.is_some() {
                debug_assert!(entry.old.is_none(), "stage rejects an occupied old slot");
                if entry.native_generation.is_none()
                    && let Some(record) = &entry.native_generation_record
                {
                    record.abandon_prepared();
                }
                if let Some(callable) = entry.callable.take() {
                    entry.callable_old = Some(CallableOldGeneration::Old(callable));
                }
                entry.old = entry.curr.take();
                entry.info_old = entry.info.take();
                entry.source_path_old = entry.source_path.take();
                entry.nif_old = entry.nif.take();
                entry.native_generation_record_old = entry.native_generation_record.take();
                entry.native_generation_old = entry.native_generation.take().and_then(|seal| {
                    seal.record
                        .transition(CommittedGenerationLifecycle::Old)
                        .then_some(seal)
                });
                LoadResult::Upgraded
            } else {
                LoadResult::Loaded
            };
            entry.callable = Some(Arc::new(CallableGenerationRecord {
                identity: CallableGenerationIdentity {
                    code_server,
                    generation,
                },
                module: Arc::clone(&candidate.module),
            }));
            entry.curr = Some(candidate.module);
            entry.info = Some(candidate.info);
            entry.source_path = candidate.source_path;
            entry.nif = candidate.nif;
            entry.native_generation_record = native_record.map(Arc::clone);
            debug_assert!(
                entry.native_generation.is_none(),
                "a newly committed current generation is unsealed until postcommit"
            );
            entry.debug_assert_callable_pairing();
            result
        };

        self.note_nif_interception(&prepared.interception_module, prepared.vsn.as_deref());
        if let Some(started) = started {
            let outcome = match &result {
                LoadResult::Loaded => "loaded",
                LoadResult::Upgraded => "upgraded",
                LoadResult::NotPurged => "not_purged",
            };
            tracing::trace!(
                target: "dreamvm_code_server::load",
                module = prepared.interception_module,
                outcome,
                publish_us = started.elapsed().as_micros(),
                "module generation published"
            );
        }
        result
    }

    fn reserve_generation_records(
        &mut self,
        modules: Vec<(Atom, Arc<DreamModule>)>,
    ) -> (Vec<ReservedGenerationRecord>, GenerationCommitReceipt) {
        let Some(authority) = self.native_generation_authority.as_ref().map(Arc::clone) else {
            return (
                Vec::new(),
                GenerationCommitReceipt {
                    code_server_id: self.code_server_id,
                    state: GenerationReservationState::NativeServiceDisabled,
                    records: Vec::new(),
                },
            );
        };
        let Ok(count) = u64::try_from(modules.len()) else {
            return (
                Vec::new(),
                GenerationCommitReceipt {
                    code_server_id: self.code_server_id,
                    state: GenerationReservationState::GenerationExhausted,
                    records: Vec::new(),
                },
            );
        };
        let Some(next_native_generation) = self.next_native_generation.checked_add(count) else {
            return (
                Vec::new(),
                GenerationCommitReceipt {
                    code_server_id: self.code_server_id,
                    state: GenerationReservationState::GenerationExhausted,
                    records: Vec::new(),
                },
            );
        };

        // Allocate every record and the complete receipt vector before the
        // caller mutates any interpreter generation. `Arc::new` is the only
        // owner allocation; postcommit sealing only moves these values.
        let mut records = Vec::with_capacity(modules.len());
        let mut receipt_records = Vec::with_capacity(modules.len());
        for (offset, (module, exact_owner)) in modules.into_iter().enumerate() {
            let offset = u64::try_from(offset).expect("offset is bounded by the converted count");
            let generation = NonZeroU64::new(
                self.next_native_generation
                    .checked_add(offset)
                    .expect("the complete identity range was checked"),
            )
            .expect("native generation identities start at one");
            let record = Arc::new(GenerationRecord::prepared(
                Arc::clone(&authority),
                generation,
                exact_owner,
            ));
            receipt_records.push(GenerationReceiptRecord {
                module: module.clone(),
                record: Arc::downgrade(&record),
            });
            records.push(ReservedGenerationRecord { module, record });
        }
        self.next_native_generation = next_native_generation;
        (
            records,
            GenerationCommitReceipt {
                code_server_id: self.code_server_id,
                state: GenerationReservationState::Reserved,
                records: receipt_records,
            },
        )
    }

    /// Commit staged modules while retaining exact native postcommit receipts.
    ///
    /// Every token and native identity is validated and reserved before the
    /// first interpreter generation changes. NIF resource publication,
    /// interception metadata, and result/container capacity are prepared in
    /// that same precommit interval. A validation or preparation failure
    /// reverses resource publication already performed for earlier batch
    /// members and terminal-aborts every exact offered candidate because its
    /// token has been consumed. Foreign and stale tokens cannot remove a newer
    /// candidate. Once preparation completes, the whole code-server commit
    /// only moves preallocated values. The returned receipt is not a seal. The
    /// scheduler must retain it through dispatch registration, the VM
    /// module-generation increment, and the code-cache epoch bump, then consume
    /// it with [`Self::finish_generation_publication`]. Dropping it leaves
    /// every committed interpreter generation valid but incapable of native
    /// publication.
    #[doc(hidden)]
    pub fn commit_staged_modules_for_publication(
        &mut self,
        tokens: Vec<StagedModuleToken>,
    ) -> Result<(Vec<LoadResult>, GenerationCommitReceipt), GenerationCommitError> {
        let mut names = HashSet::with_capacity(tokens.len());
        let mut modules = Vec::with_capacity(tokens.len());
        for token in &tokens {
            if !names.insert(token.module.clone()) {
                let error = GenerationCommitError::DuplicateModule {
                    module: token.module.clone(),
                };
                self.terminalize_failed_publication_batch(&tokens);
                return Err(error);
            }
            let module = match self.validate_staged_publication_token(token) {
                Ok(module) => module,
                Err(error) => {
                    self.terminalize_failed_publication_batch(&tokens);
                    return Err(error.into());
                }
            };
            modules.push((token.module.clone(), module));
        }
        let (generation_records, receipt) = self.reserve_generation_records(modules);
        self.observed_nif_interceptions.reserve(tokens.len());
        let mut prepared_commits = Vec::with_capacity(tokens.len());
        let mut results = Vec::with_capacity(tokens.len());
        for token in &tokens {
            prepared_commits.push(self.prepare_staged_module_metadata(token));
        }
        for index in 0..tokens.len() {
            if let Err(error) = self
                .publish_staged_module_resource_types(&tokens[index], &mut prepared_commits[index])
            {
                for (prepared_token, prepared) in
                    tokens[..index].iter().zip(&prepared_commits[..index])
                {
                    self.roll_back_staged_commit_preparation(prepared_token, prepared);
                }
                self.terminalize_failed_publication_batch(&tokens);
                return Err(error.into());
            }
        }
        for (index, (token, prepared)) in tokens.into_iter().zip(prepared_commits).enumerate() {
            let native_record = generation_records.get(index).map(|reserved| {
                debug_assert_eq!(reserved.module, token.module);
                &reserved.record
            });
            results.push(self.commit_prepared_staged_module(token, prepared, native_record, None));
        }
        drop(generation_records);
        Ok((results, receipt))
    }

    /// Consume an exact receipt after the complete scheduler publication.
    ///
    /// The method validates the whole batch before installing any seal. Once
    /// validation succeeds, sealing is allocation-free and infallible because
    /// every record and identity was reserved before interpreter mutation.
    #[doc(hidden)]
    pub fn finish_generation_publication(
        &mut self,
        mut receipt: GenerationCommitReceipt,
    ) -> Result<GenerationSealCompletion, GenerationSealError> {
        if receipt.code_server_id != self.code_server_id {
            return Err(GenerationSealError::ForeignReceipt);
        }
        match receipt.state {
            GenerationReservationState::NativeServiceDisabled => {
                return Ok(GenerationSealCompletion::NativeServiceDisabled);
            }
            GenerationReservationState::GenerationExhausted => {
                return Ok(GenerationSealCompletion::GenerationExhausted);
            }
            GenerationReservationState::Reserved => {}
        }

        for (index, prepared) in receipt.records.iter().enumerate() {
            if receipt.records[..index]
                .iter()
                .any(|earlier| earlier.module == prepared.module)
            {
                return Err(GenerationSealError::DuplicateModule {
                    module: prepared.module.clone(),
                });
            }
            let Some(entry) = self.modules.get(&prepared.module) else {
                return Err(GenerationSealError::StaleGeneration {
                    module: prepared.module.clone(),
                });
            };
            let Some(record) = prepared.record.upgrade() else {
                return Err(GenerationSealError::StaleGeneration {
                    module: prepared.module.clone(),
                });
            };
            if entry.native_generation.is_some()
                || !entry
                    .native_generation_record
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record))
                || !entry
                    .curr
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record.module))
                || !self
                    .native_generation_authority
                    .as_ref()
                    .is_some_and(|authority| Arc::ptr_eq(authority, &record.authority))
                || !record.is_prepared()
            {
                return Err(GenerationSealError::StaleGeneration {
                    module: prepared.module.clone(),
                });
            }
        }

        let generations = receipt.records.len();
        let records = std::mem::take(&mut receipt.records);
        for prepared in records {
            let record = prepared
                .record
                .upgrade()
                .expect("the validated code-server record remains owned by its entry");
            record.seal_current();
            let entry = self
                .modules
                .get_mut(&prepared.module)
                .expect("the complete receipt batch was validated");
            debug_assert!(
                entry
                    .native_generation_record
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &record))
            );
            entry.native_generation = Some(CommittedGenerationSeal { record });
        }
        Ok(GenerationSealCompletion::Sealed { generations })
    }

    /// Observe lifecycle only; this grants no seal or generation identity.
    #[doc(hidden)]
    pub fn committed_generation_snapshot(
        &self,
        name: &Atom,
        generation: ModuleGeneration,
    ) -> Option<CommittedGenerationSnapshot> {
        let entry = self.modules.get(name)?;
        match generation {
            ModuleGeneration::Current => entry.native_generation.as_ref(),
            ModuleGeneration::Old => entry.native_generation_old.as_ref(),
        }
        .map(|seal| seal.record.snapshot())
    }

    /// The exact callable identity this server stamped onto one of `name`'s
    /// generations: `(code server, generation ordinal)`.
    ///
    /// Maintainer evidence for the generation lifecycle. `None` means the slot
    /// holds no published generation. Unlike the native seal this exists in
    /// every VM, because interpreter execution is what the authority admits.
    #[doc(hidden)]
    pub fn callable_generation_snapshot(
        &self,
        name: &Atom,
        generation: ModuleGeneration,
    ) -> Option<CallableGenerationSnapshot> {
        let entry = self.modules.get(name)?;
        let (record, lifecycle) = match generation {
            ModuleGeneration::Current => (
                entry.callable.as_ref()?,
                CallableGenerationLifecycle::Current,
            ),
            ModuleGeneration::Old => {
                let generation = entry.callable_old.as_ref()?;
                if !generation.is_logically_resident() {
                    return None;
                }
                (generation.record(), generation.lifecycle())
            }
        };
        Some(CallableGenerationSnapshot {
            code_server: record.identity.code_server,
            generation: record.identity.generation,
            lifecycle,
            live_leases: Arc::strong_count(record).saturating_sub(1),
        })
    }

    /// Resolve and admit one local closure against this server's exact slots.
    ///
    /// Current is checked first by the closure's logical ErlFunEntry identity.
    /// Old is considered only when a distinct current generation does not own
    /// that identity. Raw module owners do not enter this authority seam.
    #[doc(hidden)]
    pub fn admit_local_fun(&self, closure: &FunClosure) -> CallableGenerationAdmission {
        let Some(entry) = self.modules.get(closure.module.atom()) else {
            return CallableGenerationAdmission::NoModule;
        };
        let digest = closure.new_uniq.as_deref();
        if let Some(record) = entry.callable.as_ref()
            && record.module.owns_local_fun(digest)
        {
            return CallableGenerationAdmission::Callable(CallableGenerationLease {
                record: Arc::clone(record),
            });
        }
        if let Some(old) = entry.callable_old.as_ref()
            && old.record().module.owns_local_fun(digest)
        {
            return match old {
                CallableOldGeneration::Old(record) => {
                    CallableGenerationAdmission::Callable(CallableGenerationLease {
                        record: Arc::clone(record),
                    })
                }
                CallableOldGeneration::PurgePending {
                    record, control, ..
                }
                | CallableOldGeneration::PurgeKilling {
                    record, control, ..
                } => match control.current() {
                    None => CallableGenerationAdmission::Pending(CallableGenerationRetry {
                        resolution: control.resolution.subscribe(),
                        control: Arc::clone(control),
                    }),
                    Some(CallablePurgeResolution::Aborted) => {
                        CallableGenerationAdmission::Callable(CallableGenerationLease {
                            record: Arc::clone(record),
                        })
                    }
                    Some(CallablePurgeResolution::Completed) => {
                        if entry.curr.is_some() {
                            CallableGenerationAdmission::Unloaded
                        } else {
                            CallableGenerationAdmission::NoModule
                        }
                    }
                },
            };
        }
        if entry.curr.is_some() {
            CallableGenerationAdmission::Unloaded
        } else {
            CallableGenerationAdmission::NoModule
        }
    }

    /// Admit a call that resolves by MFA into the exact current generation.
    #[doc(hidden)]
    pub fn admit_current_module(&self, name: &Atom) -> Option<CallableGenerationLease> {
        let record = self.modules.get(name)?.callable.as_ref()?;
        Some(CallableGenerationLease {
            record: Arc::clone(record),
        })
    }

    // -----------------------------------------------------------------------
    // Module loading
    // -----------------------------------------------------------------------

    /// Stage a candidate generation without changing the callable module.
    ///
    /// A module may have one pending candidate. Staging is rejected when a
    /// candidate is already pending or both callable slots are occupied. A
    /// deleted module has an empty current slot and a retained old generation;
    /// that shape may stage a replacement into the empty current slot.
    /// Rejection leaves every existing generation untouched. `source_path`
    /// travels with the candidate so commit publishes executable code, durable
    /// metadata, and filename as one generation.
    ///
    /// # Errors
    ///
    /// Returns [`StageModuleError`] when the module is loaded and sticky
    /// (`StickyDirectory`), already has a candidate awaiting an `on_load`
    /// decision (`PendingCandidate`), or has both callable slots occupied so
    /// the old generation must be purged first (`NotPurged`). Once this code
    /// server has issued every candidate generation, an otherwise admissible
    /// stage returns `GenerationExhausted`. Rejection leaves the clock and all
    /// module entries unchanged.
    pub fn stage_module(
        &mut self,
        module: Arc<DreamModule>,
        info: LoadedModuleInfo,
        source_path: Option<LoadedFilename>,
    ) -> Result<StagedModuleToken, StageModuleError> {
        let name = info.name.clone();
        self.reconcile_abandoned_hard_purge(&name);
        let activates_preloaded_wrapper =
            self.preloaded_set.contains(&name) && !self.is_curr_loaded(&name);
        if self.is_sticky(&name) && !activates_preloaded_wrapper {
            return Err(StageModuleError::StickyDirectory { module: name });
        }
        if let Some(entry) = self.modules.get(&name) {
            if entry.pending.is_some() {
                return Err(StageModuleError::PendingCandidate { module: name });
            }
            if entry
                .callable_old
                .as_ref()
                .is_some_and(CallableOldGeneration::is_retiring)
                || entry.curr.is_some() && entry.old.is_some()
            {
                return Err(StageModuleError::NotPurged { module: name });
            }
        }
        let generation = self.candidate_generation.issue().ok_or_else(|| {
            StageModuleError::GenerationExhausted {
                module: name.clone(),
            }
        })?;
        let entry = self
            .modules
            .entry(name.clone())
            .or_insert_with(|| ModuleEntry::new(name.clone()));
        entry.pending = Some(PendingModule {
            module,
            info,
            source_path,
            nif: None,
            generation,
        });
        Ok(StagedModuleToken {
            module: name,
            code_server_id: self.code_server_id,
            generation,
        })
    }

    /// Stage a complete all-or-none candidate batch.
    ///
    /// Every candidate uses the same validation and nonwrapping generation
    /// clock as [`Self::stage_module`]. If one candidate fails, this method
    /// aborts every earlier candidate staged by this call before returning the
    /// exact error. Issued generations remain burned, so a rollback cannot
    /// resurrect a stale token.
    ///
    /// # Errors
    ///
    /// Returns the first [`StageModuleError`] in input order after removing
    /// every pending candidate created by this batch.
    #[doc(hidden)]
    pub fn stage_modules_atomically(
        &mut self,
        candidates: Vec<(Arc<DreamModule>, LoadedModuleInfo, Option<LoadedFilename>)>,
    ) -> Result<Vec<StagedModuleToken>, StageModuleError> {
        let mut staged = Vec::with_capacity(candidates.len());
        for (module, info, source_path) in candidates {
            match self.stage_module(module, info, source_path) {
                Ok(token) => staged.push(token),
                Err(error) => {
                    for token in staged {
                        self.abort_staged_module(token)
                            .expect("an atomic stage prefix retains its exact candidates");
                    }
                    return Err(error);
                }
            }
        }
        Ok(staged)
    }

    /// Return the candidate awaiting an `on_load` decision for `name`.
    ///
    /// This lookup is intentionally separate from [`Self::lookup_current`]: a
    /// pending candidate is not callable and does not make `is_loaded` true.
    pub fn pending_module(&self, name: &Atom) -> Option<&PendingModule> {
        self.modules.get(name)?.pending.as_ref()
    }

    /// Commit the token's staged candidate as one atomic generation transition.
    ///
    /// With no current generation this is a first load. Otherwise the complete
    /// current generation moves to old before the complete candidate becomes
    /// current. NIF interception is recorded here, never at stage time.
    ///
    /// # Errors
    ///
    /// Returns [`PendingModuleError`] when the module has no staged candidate
    /// (`NoCandidate`), the token belongs to another code server or an earlier
    /// candidate (`StaleCandidate`), the candidate is still running its NIF
    /// initialization callback (`NifLoadInFlight`), or its resource types
    /// collide with the VM's resource table (`ResourceType`). Because this
    /// operation consumes the token, a precommit error terminal-aborts the
    /// exact offered candidate. A foreign or stale token cannot remove a newer
    /// candidate.
    ///
    /// # Panics
    ///
    /// Does not panic under ordinary use. The internal
    /// `entry.pending.take().expect("candidate was just observed")` is safe
    /// by construction: this method holds `&mut self` for its whole body, so
    /// nothing can clear `pending` between the `NoCandidate` check above and
    /// the `take()` a few lines later.
    pub fn commit_staged_module(
        &mut self,
        token: StagedModuleToken,
    ) -> Result<LoadResult, PendingModuleError> {
        let timed = tracing::enabled!(
            target: "dreamvm_code_server::load",
            tracing::Level::TRACE
        );
        let started = timed.then(std::time::Instant::now);
        if let Err(error) = self.validate_staged_publication_token(&token) {
            // The consumed token cannot be returned to its caller. Make the
            // exact candidate terminal instead of orphaning a pending
            // generation with no remaining finalization authority.
            let _ = self.abort_staged_module_ref(&token);
            return Err(error);
        }
        self.observed_nif_interceptions.reserve(1);
        let mut prepared = self.prepare_staged_module_metadata(&token);
        if let Err(error) = self.publish_staged_module_resource_types(&token, &mut prepared) {
            let _ = self.abort_staged_module_ref(&token);
            return Err(error);
        }
        Ok(self.commit_prepared_staged_module(token, prepared, None, started))
    }

    /// Discard the token's staged candidate without changing current or old code.
    ///
    /// Aborting a first load removes the otherwise-empty registry entry, so it
    /// remains absent from current lookup and registry enumeration.
    ///
    /// # Errors
    ///
    /// Returns [`PendingModuleError::NoCandidate`] when the module has no
    /// staged candidate, or [`PendingModuleError::StaleCandidate`] when the
    /// token belongs to another code server or an earlier candidate.
    ///
    /// # Panics
    ///
    /// Does not panic under ordinary use. The internal
    /// `entry.pending.take().expect("candidate was just observed")` is safe
    /// by construction: this method holds `&mut self` for its whole body, so
    /// nothing can clear `pending` between the `NoCandidate` check above and
    /// the `take()` a few lines later.
    pub fn abort_staged_module(
        &mut self,
        token: StagedModuleToken,
    ) -> Result<(), PendingModuleError> {
        self.abort_staged_module_ref(&token)
    }

    /// Load a `DreamModule` + [`LoadedModuleInfo`] pair immediately.
    ///
    /// This compatibility operation stages and commits in one call for callers
    /// that do not yet run an `on_load` transaction. New hook-aware callers use
    /// [`Self::stage_module`] and finalize explicitly.
    ///
    /// Implements the existing two-version result contract:
    /// - No existing entry:   install as `curr`. Returns `Loaded`.
    /// - `curr` exists, no `old`: promote `curr` -> `old`, install new `curr`.
    ///   Returns `Upgraded`.
    /// - Both `curr` and `old`, or `pending`, are occupied: finalize or purge
    ///   first. Returns `NotPurged`.
    /// - Candidate generation is exhausted: preserve every module entry and
    ///   return the compatibility surface's collapsed `NotPurged` result.
    ///
    /// This mirrors OTP's `code_server` prepare-old path and its `not_purged`
    /// return when the old slot is occupied.
    ///
    /// # Panics
    ///
    /// Does not panic under ordinary use. The internal
    /// `self.commit_staged_module(token).expect(...)` covers the whole
    /// [`PendingModuleError`] set, but only [`Self::stage_module`]'s own
    /// freshly minted token is ever passed to it, with no NIF binding
    /// attached yet, and no other call can run in between (this method
    /// holds `&mut self` throughout): `NoCandidate` and `StaleCandidate`
    /// cannot fire because nothing else touched the entry since staging, and
    /// `NifLoadInFlight` / `ResourceType` cannot fire because `stage_module`
    /// always sets the fresh candidate's `nif` field to `None`.
    pub fn load_module(&mut self, module: Arc<DreamModule>, info: LoadedModuleInfo) -> LoadResult {
        let name = info.name.clone();
        let Ok(token) = self.stage_module(module, info, None) else {
            return LoadResult::NotPurged;
        };
        debug_assert_eq!(token.module(), &name);
        self.commit_staged_module(token)
            .expect("a candidate staged by this operation remains pending")
    }

    /// Announce and record a native NIF-package interception when its module
    /// loads. Loud-once on the collision; warn-not-fail on version drift.
    ///
    /// No-op for any module not in [`crate::nif_interception`], the common
    /// case, one cheap linear scan of a handful of static entries.
    fn note_nif_interception(&mut self, module: &str, vsn: Option<&str>) {
        let Some(entry) = crate::nif_interception::by_module(module) else {
            return;
        };
        let first_seen = self.observed_nif_interceptions.insert(entry.package);
        if first_seen {
            tracing::info!(
                package = entry.package,
                module,
                native_impl = entry.native_impl,
                verified_against = entry.verified_against.provenance,
                "Native NIF interception: DREAM serves this package's NIF surface \
                 with native kernels; the .so is not loaded"
            );
        }
        // Drift is a real per-load signal (a drifted reload is worth re-flagging),
        // so it is not gated on first_seen -- but it only fires for a module that
        // carries a range-checkable `-vsn`; an implicit MD5 vsn stays silent.
        if let Some(vsn) = vsn
            && entry.verified_against.is_drift(vsn)
        {
            tracing::warn!(
                package = entry.package,
                module,
                loaded_vsn = vsn,
                verified_against = entry.verified_against.provenance,
                "Native NIF interception: loaded module version is outside the \
                 verified-against range; native kernels may not match this \
                 package version (warn-not-fail)"
            );
        }
    }

    /// The native NIF-package interceptions this code server has observed at
    /// load, keyed by package name.
    ///
    /// This is the read seam used by `dreamvm:native_info`.
    pub fn observed_nif_interceptions(&self) -> &HashSet<&'static str> {
        &self.observed_nif_interceptions
    }

    /// Whether a [`CodeServer::load_module`] of `name` would succeed without a
    /// preceding purge or pending-candidate finalization.
    ///
    /// This is the purge-state probe the cluster-reload coordinator needs at
    /// *prepare* time so that a `prepared` vote implies the per-node commit can
    /// install. A module that is unregistered, holds only a `curr`, or holds
    /// only a deleted `old` generation can load. A pending candidate or two
    /// occupied callable slots makes the immediate compatibility load return
    /// [`LoadResult::NotPurged`].
    ///
    /// This is the pure-predicate version of OTP's `code_server` prepare-old
    /// branch, which returns `{error, not_purged}` when preparing a new
    /// generation would require a third callable slot.
    pub fn can_load(&self, name: &Atom) -> bool {
        match self.modules.get(name) {
            None => true,
            Some(entry) => {
                entry.pending.is_none()
                    && !entry
                        .callable_old
                        .as_ref()
                        .is_some_and(|old| old.is_retiring() && old.has_live_leases())
                    && !(entry.curr.is_some() && self.has_old_code(name))
            }
        }
    }

    /// Classify canonical load-binary staging before sticky validation.
    #[doc(hidden)]
    pub fn load_binary_stage_state(&mut self, name: &Atom) -> LoadBinaryStageState {
        self.reconcile_abandoned_hard_purge(name);
        let Some(entry) = self.modules.get(name) else {
            return LoadBinaryStageState::Ready;
        };
        if entry.pending.is_some() {
            return LoadBinaryStageState::PendingCandidate;
        }
        match entry.callable_old.as_ref() {
            Some(CallableOldGeneration::PurgePending { control, .. })
                if control.current().is_none() =>
            {
                LoadBinaryStageState::PurgePending(CallableGenerationRetry {
                    resolution: control.resolution.subscribe(),
                    control: Arc::clone(control),
                })
            }
            Some(CallableOldGeneration::PurgeKilling { control, .. })
                if control.current().is_none() =>
            {
                LoadBinaryStageState::PurgeKilling(CallableGenerationRetry {
                    resolution: control.resolution.subscribe(),
                    control: Arc::clone(control),
                })
            }
            Some(old) if old.is_retiring() => LoadBinaryStageState::PurgeRetiring,
            _ if entry.curr.is_some() && entry.old.is_some() => LoadBinaryStageState::OccupiedOld,
            _ => LoadBinaryStageState::Ready,
        }
    }

    /// Attach a linked module-keyed Rustler registration to the exact calling
    /// code generation.
    ///
    /// OTP implements `load_nif/2` as an instruction because the caller's
    /// program counter identifies current, old, or the `on_load` candidate.
    /// DREAM uses `DreamModule` object identity for the same purpose. The
    /// immutable registration inventory only declares availability; this
    /// per-code-server state records whether one VM loaded it.
    ///
    /// Rustler compatibility seam. DREAM-native extensions should use the
    /// basename-keyed interception and ordinary code-loading path.
    #[doc(hidden)]
    pub fn begin_module_nif_load(&mut self, caller: &DreamModule) -> ModuleNifLoadResult {
        use crate::nif_interception::{module_has_owned_native_surface, module_interception};

        let module = caller.name.atom().as_str();
        let Some(interception) = module_interception(module) else {
            return ModuleNifLoadResult::NotIntercepted;
        };
        if !module_has_owned_native_surface(interception) {
            return ModuleNifLoadResult::UnsupportedEmptyRegistration;
        }

        let attempt_id = self.next_module_nif_attempt;
        self.next_module_nif_attempt = self
            .next_module_nif_attempt
            .checked_add(1)
            .expect("one code server cannot begin u64::MAX module NIF loads");

        let Some(entry) = self.modules.get_mut(caller.name.atom()) else {
            return ModuleNifLoadResult::UnknownGeneration;
        };

        if entry
            .old
            .as_deref()
            .is_some_and(|old| std::ptr::eq(old, caller))
        {
            return ModuleNifLoadResult::OldCode;
        }

        let caller_is_pending = entry
            .pending
            .as_ref()
            .is_some_and(|pending| std::ptr::eq(pending.module.as_ref(), caller));
        let caller_is_current = entry
            .curr
            .as_deref()
            .is_some_and(|current| std::ptr::eq(current, caller));
        if !caller_is_pending && !caller_is_current {
            return ModuleNifLoadResult::UnknownGeneration;
        }

        // While an on_load candidate exists, OTP targets that candidate even
        // if the direct instruction happened to run from the current code.
        // Caller identity still rejects old/foreign code; module on_load state
        // selects `this_mi` (`erl_nif.c::erts_load_nif`).
        if let Some(pending) = entry.pending.as_mut() {
            let predecessor_has_nif = if entry.curr.is_some() {
                entry.nif.is_some()
            } else {
                entry.nif_old.is_some()
            };
            if pending.nif.is_some() {
                return ModuleNifLoadResult::Reload;
            }
            if predecessor_has_nif {
                return ModuleNifLoadResult::Upgrade;
            }
            let generation = pending.generation;
            pending.nif = Some(ModuleNifBinding::Loading { attempt_id });
            return ModuleNifLoadResult::Started(ModuleNifLoadAttempt {
                module: caller.name.atom().clone(),
                code_server_id: self.code_server_id,
                attempt_id,
                target: ModuleNifLoadTarget::Pending { generation },
                interception,
            });
        }

        if caller_is_current {
            if entry.nif.is_some() {
                return ModuleNifLoadResult::Reload;
            }
            if entry.nif_old.is_some() {
                return ModuleNifLoadResult::Upgrade;
            }
            entry.nif = Some(ModuleNifBinding::Loading { attempt_id });
            return ModuleNifLoadResult::Started(ModuleNifLoadAttempt {
                module: caller.name.atom().clone(),
                code_server_id: self.code_server_id,
                attempt_id,
                target: ModuleNifLoadTarget::Current {
                    module: entry
                        .curr
                        .as_ref()
                        .expect("caller was identified as current")
                        .clone(),
                },
                interception,
            });
        }

        // A pending caller cannot reach this branch because its slot was
        // observed above; keep the fallback loud if a transition invariant is
        // ever broken.
        ModuleNifLoadResult::UnknownGeneration
    }

    /// Commit or roll back a callback result against its exact load attempt.
    ///
    /// `resources = None` is a veto (automatic registration failure, callback
    /// `false`, or panic) and clears only this attempt's staging marker. A
    /// successful set becomes immutable generation-owned state. Any intervening
    /// abort, replacement, or retry makes the token stale and publishes nothing.
    ///
    /// Rustler compatibility seam. Only the interpreter's Rustler load adapter
    /// should finalize this token; native extensions use ordinary assembly.
    ///
    /// # Errors
    ///
    /// Returns [`ModuleNifFinalizeError::Stale`] when the attempt no longer
    /// owns the generation slot it began against, and
    /// [`ModuleNifFinalizeError::ResourceType`] when a resource type in
    /// `resources` is still searchable in this VM.
    #[doc(hidden)]
    pub fn finalize_module_nif_load(
        &mut self,
        attempt: ModuleNifLoadAttempt,
        resources: Option<dreamvm_resources::NativeResourceSet>,
    ) -> Result<(), ModuleNifFinalizeError> {
        let resource_domain = Arc::clone(&self.native_resource_domain);
        let ModuleNifLoadAttempt {
            module,
            code_server_id,
            attempt_id,
            target,
            interception,
        } = attempt;
        if code_server_id != self.code_server_id {
            return Err(ModuleNifFinalizeError::Stale { module });
        }
        let Some(entry) = self.modules.get_mut(&module) else {
            return Err(ModuleNifFinalizeError::Stale { module });
        };

        let (binding, publish_now) = match target {
            ModuleNifLoadTarget::Pending { generation } => {
                let Some(pending) = entry.pending.as_mut() else {
                    return Err(ModuleNifFinalizeError::Stale { module });
                };
                if pending.generation != generation {
                    return Err(ModuleNifFinalizeError::Stale { module });
                }
                (&mut pending.nif, false)
            }
            ModuleNifLoadTarget::Current { module: target } => {
                if !entry
                    .curr
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &target))
                {
                    return Err(ModuleNifFinalizeError::Stale { module });
                }
                (&mut entry.nif, true)
            }
        };
        if !matches!(
            binding,
            Some(ModuleNifBinding::Loading {
                attempt_id: active
            }) if *active == attempt_id
        ) {
            return Err(ModuleNifFinalizeError::Stale { module });
        }

        let finalized_binding = match resources {
            Some(resources) => {
                let resources =
                    Arc::new(resources.bind_to_domain(resource_domain, interception.module));
                let opened = if publish_now {
                    resources.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
                } else {
                    resources
                        .preflight_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
                };
                if let Err(source) = opened {
                    *binding = None;
                    return Err(ModuleNifFinalizeError::ResourceType { module, source });
                }
                Some(ModuleNifBinding::Loaded {
                    resources,
                    searchable: publish_now,
                })
            }
            None => None,
        };
        *binding = finalized_binding;
        Ok(())
    }

    /// Resolve native resource registrations for one exact owned generation.
    ///
    /// Pointer identity is deliberate: a same-named `DreamModule` constructed
    /// elsewhere cannot borrow the current generation's native state. The
    /// returned `Arc` is also the generation lease retained by future resource
    /// allocations after delete/purge removes the code-server binding.
    ///
    /// Rustler compatibility seam. DREAM-native resources should carry
    /// `dreamvm_resources::Resource<T>` or `ResourceRef` explicitly rather
    /// than resolve a module-keyed generation.
    #[doc(hidden)]
    pub fn module_nif_resources(
        &self,
        module: &DreamModule,
    ) -> Option<Arc<dreamvm_resources::NativeResourceSet>> {
        match self.module_nif_binding(module)? {
            ModuleNifBinding::Loaded { resources, .. } => Some(Arc::clone(resources)),
            ModuleNifBinding::Loading { .. } => None,
        }
    }

    /// Whether a linked module-keyed NIF interception has completed for its
    /// exact current code generation.
    ///
    /// `Some(false)` deliberately distinguishes a wrapper that is merely
    /// present in a scheduler dispatch table from one whose `load_nif`
    /// transaction committed. `None` means the module has no linked
    /// interception and therefore does not need this additional readiness
    /// authority.
    ///
    /// Rustler compatibility seam. DREAM-native extensions use basename-keyed
    /// interception and ordinary module readiness.
    #[doc(hidden)]
    pub fn module_nif_interception_ready(&self, module: &Atom) -> Option<bool> {
        crate::nif_interception::module_interception(module.as_str())?;
        Some(
            self.lookup_current(module)
                .is_some_and(|current| self.module_nif_resources(&current).is_some()),
        )
    }

    /// Number of native resource types committed for an exact owned generation.
    ///
    /// Returns `None` for an unregistered, foreign, or in-flight generation.
    /// This is Rustler compatibility introspection; DREAM-native resources use
    /// their explicit resource handles and registries.
    #[doc(hidden)]
    pub fn module_nif_resource_count(&self, module: &DreamModule) -> Option<usize> {
        match self.module_nif_binding(module)? {
            ModuleNifBinding::Loaded { resources, .. } => Some(resources.len()),
            ModuleNifBinding::Loading { .. } => None,
        }
    }

    /// Native binding attached to one exact current, old, or pending module.
    fn module_nif_binding(&self, module: &DreamModule) -> Option<&ModuleNifBinding> {
        let entry = self.modules.get(module.name.atom())?;
        if entry
            .curr
            .as_deref()
            .is_some_and(|current| std::ptr::eq(current, module))
        {
            entry.nif.as_ref()
        } else if entry
            .old
            .as_deref()
            .is_some_and(|old| std::ptr::eq(old, module))
        {
            entry.nif_old.as_ref()
        } else if entry
            .pending
            .as_ref()
            .is_some_and(|pending| std::ptr::eq(pending.module.as_ref(), module))
        {
            entry
                .pending
                .as_ref()
                .and_then(|pending| pending.nif.as_ref())
        } else {
            None
        }
    }

    /// Move the complete current generation to old without installing a
    /// replacement.
    ///
    /// Pending candidates are independent and remain staged. Callers map the
    /// typed outcome to `code:delete/1` or raw `erlang:delete_module/1` terms.
    pub fn delete_current(&mut self, name: &Atom) -> DeleteResult {
        self.reconcile_abandoned_hard_purge(name);
        let Some(entry) = self.modules.get_mut(name) else {
            return DeleteResult::NotLoaded;
        };
        if entry.old.is_some() {
            return DeleteResult::OldOccupied;
        }
        if entry.curr.is_none() {
            return DeleteResult::NotLoaded;
        }
        if entry.nif.as_ref().is_some_and(ModuleNifBinding::is_loading) {
            return DeleteResult::NifLoadInFlight;
        }
        if let Some(callable) = entry.callable.take() {
            // A deleted module keeps running the generation it was deleted
            // from, so its callable authority follows the module to `old`
            // rather than closing.
            entry.callable_old = Some(CallableOldGeneration::Old(callable));
        }
        entry.old = entry.curr.take();
        entry.info_old = entry.info.take();
        entry.source_path_old = entry.source_path.take();
        entry.nif_old = entry.nif.take();
        if entry.native_generation.is_none()
            && let Some(record) = &entry.native_generation_record
        {
            record.abandon_prepared();
        }
        entry.native_generation_record_old = entry.native_generation_record.take();
        entry.native_generation_old = entry.native_generation.take().and_then(|seal| {
            seal.record
                .transition(CommittedGenerationLifecycle::Old)
                .then_some(seal)
        });
        entry.debug_assert_callable_pairing();
        DeleteResult::Deleted
    }

    /// Discard an immediately committed generation after a failed legacy
    /// `on_load`, restoring the complete old generation when one exists.
    pub(crate) fn discard_failed_current(&mut self, name: &Atom) {
        self.reconcile_abandoned_hard_purge(name);
        let remove_entry = {
            let Some(entry) = self.modules.get_mut(name) else {
                return;
            };
            let hard_purge_claimed = matches!(
                entry.callable_old,
                Some(CallableOldGeneration::PurgeKilling { .. })
            );
            entry.curr = None;
            entry.info = None;
            entry.source_path = None;
            // A rejected publication retires exactly the generation it
            // published. Dropping the owner closes it, so no later reload,
            // rollback, or identical byte sequence can resurrect it.
            entry.callable = None;
            if let Some(nif) = &mut entry.nif {
                nif.unlink_resource_types();
            }
            entry.nif = None;
            if entry.native_generation.is_none()
                && let Some(record) = &entry.native_generation_record
            {
                record.abandon_prepared();
            }
            if let Some(seal) = entry.native_generation.take()
                && seal
                    .record
                    .transition(CommittedGenerationLifecycle::Replaced)
            {
                let _ = seal
                    .record
                    .transition(CommittedGenerationLifecycle::Retired);
            }
            entry.native_generation_record = None;
            if entry.old.is_some() && !hard_purge_claimed {
                entry.curr = entry.old.take();
                entry.info = entry.info_old.take();
                entry.source_path = entry.source_path_old.take();
                entry.nif = entry.nif_old.take();
                if let Some(callable) = entry.callable_old.take() {
                    entry.callable = Some(callable.restore_to_current());
                }
                entry.native_generation_record = entry.native_generation_record_old.take();
                entry.native_generation = entry.native_generation_old.take().and_then(|seal| {
                    seal.record
                        .transition(CommittedGenerationLifecycle::Current)
                        .then_some(seal)
                });
            }
            entry.debug_assert_callable_pairing();
            !entry.has_generation()
        };
        if remove_entry {
            self.modules.remove(name);
        }
    }

    /// Reverse the most recent [`LoadResult::Upgraded`] swap: re-promote `old`
    /// back to `curr`, discarding the current generation.
    ///
    /// This is the registry leg of a cluster-reload rollback. After a hot reload
    /// installs v2 as `curr` (v1 demoted to `old`), an operator- or
    /// failure-driven rollback re-promotes v1: `curr` is dropped and `old`
    /// becomes `curr` again. The two-version model already retains the prior
    /// generation until it is purged, so rollback is a swap, not a reload.
    ///
    /// Returns:
    /// - [`RollbackResult::RolledBack`] when an `old` generation existed and was
    ///   re-promoted (the common case: rolling back a still-unpurged upgrade).
    /// - [`RollbackResult::NoPriorGeneration`] when there is no `old` to roll back
    ///   to (a fresh first-ever load, or the old generation was already purged).
    ///   The caller must treat this as a failed rollback: there is nothing to
    ///   restore, and silently leaving the broken `curr` in place is the hazard
    ///   the resilience guidance says to fail loud on.
    ///
    /// There is no single `code:rollback/1` BIF; this mirrors the
    /// `finish_after_on_load` Keep=false restore path, which re-promotes the
    /// previous current version when a load is rejected. DREAM reuses that
    /// restore mechanic for a post-commit cluster rollback.
    pub fn rollback_to_old(&mut self, name: &Atom) -> RollbackResult {
        self.reconcile_abandoned_hard_purge(name);
        let entry = match self.modules.get_mut(name) {
            Some(e) => e,
            None => return RollbackResult::NoPriorGeneration,
        };
        if entry.old.is_none() {
            return RollbackResult::NoPriorGeneration;
        }
        if matches!(
            entry.callable_old,
            Some(CallableOldGeneration::PurgeKilling { .. })
        ) {
            return RollbackResult::PurgeInProgress;
        }
        // Re-promote old -> curr, discarding the current (rolled-back) version.
        // Symmetric with the on_load Keep=false restore: info and source_path
        // both follow curr so is_loaded reports the restored generation's path.
        if let Some(nif) = &mut entry.nif {
            nif.unlink_resource_types();
        }
        if entry.native_generation.is_none()
            && let Some(record) = &entry.native_generation_record
        {
            record.abandon_prepared();
        }
        if let Some(seal) = entry.native_generation.take()
            && seal
                .record
                .transition(CommittedGenerationLifecycle::Replaced)
        {
            let _ = seal
                .record
                .transition(CommittedGenerationLifecycle::Retired);
        }
        entry.native_generation_record = None;
        // The rolled-back generation retires here for the same reason a
        // rejected `on_load` retires its candidate: it was published and is
        // now being withdrawn.
        entry.callable = None;
        entry.curr = entry.old.take();
        entry.info = entry.info_old.take();
        entry.source_path = entry.source_path_old.take();
        entry.nif = entry.nif_old.take();
        if let Some(callable) = entry.callable_old.take() {
            entry.callable = Some(callable.restore_to_current());
        }
        entry.native_generation_record = entry.native_generation_record_old.take();
        entry.native_generation = entry.native_generation_old.take().and_then(|seal| {
            seal.record
                .transition(CommittedGenerationLifecycle::Current)
                .then_some(seal)
        });
        entry.debug_assert_callable_pairing();
        RollbackResult::RolledBack
    }

    // -----------------------------------------------------------------------
    // Lazy on-disk loading (the code search path)
    // -----------------------------------------------------------------------

    /// Ensure `module` is loaded, resolving it lazily from the code path if
    /// not already registered.
    ///
    /// This is DREAM's `code:ensure_loaded/1`. If the module already has a
    /// `curr` generation, it returns [`EnsureLoaded::AlreadyLoaded`] without
    /// touching the filesystem (OTP short-circuits on `is_loaded/1`).
    /// Otherwise it:
    ///
    /// 1. Resolves `<module>.beam` on `path` ([`CodePath::which`]). A miss is
    ///    [`CodeServerError::NoFile`] (OTP `{error, nofile}`).
    /// 2. Reads the file (synchronous `std::fs::read`).
    /// 3. Consults an exact-source boot-image candidate when one is attached,
    ///    otherwise parses and lowers the selected raw BEAM bytes.
    /// 4. Registers both via [`CodeServer::load_module`].
    ///
    /// # Sync vs async I/O
    ///
    /// This path uses a synchronous file read. It is the eager-resolution
    /// entry point (boot-time `primLoad`, `code:ensure_loaded/1` from a BIF).
    /// The async, scheduler-friendly read for hot reload lives in
    /// [`crate::async_loader::load_beam_file`]; callers on the scheduler hot
    /// path use that and then call [`CodeServer::load_module`] directly.
    ///
    /// # Errors
    ///
    /// Returns [`CodeServerError::NoFile`] when no `.beam` is found on the
    /// path, [`CodeServerError::SourceRead`] for an unreadable source, and
    /// [`CodeServerError::Parse`] or [`CodeServerError::Lower`] when the
    /// selected bytes fail decoding or IR lowering.
    pub fn ensure_loaded(
        &mut self,
        module: &Atom,
        path: &CodePath,
        atoms: &impl dreamvm_ir::AtomLowerer,
        bifs: &impl dreamvm_ir::BifResolver,
    ) -> Result<EnsureLoaded, CodeServerError> {
        // Use `is_curr_loaded` (physical `curr` slot only), NOT `is_loaded`:
        // `is_loaded` includes `preloaded_set` entries that have no `curr` slot,
        // which would cause `ensure_loaded` to return `AlreadyLoaded` before the
        // `.beam` is read from disk. The scheduler's `ensure_module_loaded` would
        // then return `Ok(true)` while `lookup_current` is `None`, failing to
        // register the module in the dispatch table, and every subsequent dispatch
        // attempt raises `ModuleNotLoaded` -> infinite loop. See `is_curr_loaded`
        // doc for the full invariant.
        if self.is_curr_loaded(module) {
            return Ok(EnsureLoaded::AlreadyLoaded);
        }

        let resolved = path
            .resolve_module(module)
            .map_err(|source| CodeServerError::SourceRead {
                module: module.as_str().to_string(),
                source,
            })?
            .ok_or_else(|| CodeServerError::NoFile(module.as_str().to_string()))?;
        let prepared =
            crate::prepare_resolved_module(module, &resolved, atoms, bifs).map_err(|error| {
                match error {
                    crate::PrepareResolvedModuleError::RawParse { module, detail } => {
                        CodeServerError::Parse { module, detail }
                    }
                    crate::PrepareResolvedModuleError::RawModuleName { expected, actual } => {
                        let detail = format!(
                            "code path resolved {expected} but the BEAM file defines {actual}"
                        );
                        CodeServerError::Parse {
                            module: expected,
                            detail,
                        }
                    }
                    other => CodeServerError::Lower {
                        module: module.as_str().to_owned(),
                        detail: other.to_string(),
                    },
                }
            })?;
        self.load_module(Arc::new(prepared.module), prepared.info);
        // Record the resolved path so `code:is_loaded/1` can return it.
        // For .ez archive entries the path is the virtual path (archive + in-archive
        // sub-path); for regular files it is the absolute on-disk path.
        self.set_source_path(module, resolved.filename);
        Ok(EnsureLoaded::Loaded)
    }

    // -----------------------------------------------------------------------
    // Lookup
    // -----------------------------------------------------------------------

    /// Look up the current (active) module by name.
    ///
    /// Returns `None` if the module is not loaded (not registered, pending
    /// first load, or only the old generation remains).
    pub fn lookup_current(&self, name: &Atom) -> Option<Arc<DreamModule>> {
        self.modules.get(name)?.curr.clone()
    }

    /// Obtain a move-only exact identity for one logical old-code scan.
    ///
    /// A completed hard purge remains visible while admitted callable holders
    /// drain, then disappears once the registry is the record's sole owner.
    /// The returned value exposes only borrowed pointer matching.
    #[doc(hidden)]
    pub fn old_code_scan_identity(&self, name: &Atom) -> Option<OldCodeScanIdentity> {
        if !self.has_old_code(name) {
            return None;
        }
        Some(OldCodeScanIdentity {
            identity: self
                .modules
                .get(name)?
                .callable_old
                .as_ref()?
                .record()
                .identity,
            module: self.modules.get(name)?.old.clone()?,
        })
    }

    /// Look up the module entry by name.
    pub fn entry(&self, name: &Atom) -> Option<&ModuleEntry> {
        self.modules.get(name)
    }

    /// Whether a module name has any current, old, or pending generation.
    pub fn is_registered(&self, name: &Atom) -> bool {
        self.modules.get(name).is_some_and(|entry| {
            entry.curr.is_some() || entry.pending.is_some() || self.has_old_code(name)
        })
    }

    /// Whether a module is currently loaded (has a `curr` generation OR is a
    /// known ERTS preloaded module).
    ///
    /// OTP's `code:is_loaded/1` returns `{file, Filename}` or `false`. DREAM
    /// returns a bool; callers reconstruct the OTP tuple above this layer.
    ///
    /// The preloaded check covers the ERTS preloaded modules (`erlang`,
    /// `init`, `prim_file`, and the rest) that DREAM intercepts natively: they
    /// are never registered via `load_module/2`, so without the preloaded check
    /// `code:is_loaded(erlang)` returns `false` where OTP returns
    /// `{file, preloaded}`.
    ///
    /// This is for reporting only (`code:is_loaded/1`, `code:all_loaded/0`,
    /// `code:is_sticky/1`). The load short-circuit in `ensure_loaded` uses
    /// `is_curr_loaded` (the physical `curr` slot only) so that `preloaded_set`
    /// entries do not prevent the module from being loaded from disk when first
    /// called, which would otherwise wedge the scheduler.
    pub fn is_loaded(&self, name: &Atom) -> bool {
        let in_curr = self
            .modules
            .get(name)
            .map(|e| e.curr.is_some())
            .unwrap_or(false);
        in_curr || self.preloaded_set.contains(name)
    }

    /// Whether `name` has a `curr` entry in the module table (physically loaded
    /// from disk via `load_module/2` or `ensure_loaded`). Does NOT count
    /// `preloaded_set` entries.
    ///
    /// Used as the short-circuit gate in `ensure_loaded` to avoid a wedge where
    /// a `preloaded_set` module that is not yet physically loaded causes
    /// `ensure_loaded` to return `AlreadyLoaded` before the `.beam` is read from
    /// disk, which means `lookup_current` returns `None`, which means the scheduler
    /// cannot register it in the dispatch table, which means every dispatch attempt
    /// raises `ModuleNotLoaded` and `ensure_module_loaded` loops forever.
    pub fn is_curr_loaded(&self, name: &Atom) -> bool {
        self.modules
            .get(name)
            .map(|e| e.curr.is_some())
            .unwrap_or(false)
    }

    /// Whether the named module has logically visible old code.
    ///
    /// This normally mirrors physical old-slot residence. A completed
    /// `PurgeRetiring` slot becomes logically absent after its last admitted
    /// lease drains, before the next applicable mutation clears the physical
    /// record.
    pub fn has_old_code(&self, name: &Atom) -> bool {
        self.modules.get(name).is_some_and(|entry| {
            entry.old.is_some()
                && entry
                    .callable_old
                    .as_ref()
                    .is_none_or(CallableOldGeneration::is_logically_resident)
        })
    }

    /// Whether `name` is a sticky module.
    ///
    /// Mirrors OTP's `code:is_sticky/1`:
    /// `erlang:module_loaded(M) andalso (the {sticky, M} record exists)`. A
    /// module that is flagged sticky but not loaded reports `false`; the flag
    /// alone is not enough.
    pub fn is_sticky(&self, name: &Atom) -> bool {
        self.is_loaded(name) && self.sticky_modules.contains(name)
    }

    /// Whether `name` carries the sticky flag, ignoring whether it is loaded.
    ///
    /// OTP's `is_sticky/2` is `module_loaded(M) andalso flagged`. The registry's
    /// own [`is_sticky`](Self::is_sticky) AND-s the flag with this registry's
    /// `curr`-slot view of "loaded", which misses modules that are callable via
    /// the interpreter's flat dispatch `module_table` but were never registered
    /// in the code-server `curr` slot (preloaded or auto-loaded stdlib modules
    /// like `lists`). Callers that have the wider `module_loaded/1` union in
    /// hand combine this flag-only check with that union to reproduce OTP's
    /// exact `is_sticky` semantics for those modules. Used by the interp-level
    /// `code:is_sticky/1` and sticky load-path guards.
    pub fn is_flagged_sticky(&self, name: &Atom) -> bool {
        self.sticky_modules.contains(name)
    }

    /// Flag `name` as sticky.
    ///
    /// Mirrors OTP's `code:stick_dir/1`, which inserts one `{{sticky, M},
    /// true}` record per `.beam` in the directory. The per-module flag is the
    /// unit of stickiness, not the directory.
    pub fn stick_module(&mut self, name: Atom) {
        self.sticky_modules.insert(name);
    }

    /// Clear the sticky flag on `name`.
    ///
    /// Mirrors OTP's `code:unstick_dir/1`, which deletes the `{sticky, M}`
    /// record per `.beam`.
    pub fn unstick_module(&mut self, name: &Atom) {
        self.sticky_modules.remove(name);
    }

    /// Return the recorded loaded-from filename for the current generation of
    /// `name`, if any.
    ///
    /// Used by `code:is_loaded/1` and `code:which/1` to return the OTP-shaped
    /// `{file, Filename}` / `Filename` response. Returns `None` if the module is
    /// not loaded or if no filename was recorded for an ordinary in-memory
    /// module.
    ///
    /// ERTS preloaded modules (in `preloaded_set`) surface as
    /// `Some(LoadedFilename::Atom("preloaded"))` when their current generation
    /// has no more specific recorded filename. A path or atom recorded for the
    /// current generation takes precedence.
    pub fn source_path(&self, name: &Atom) -> Option<&LoadedFilename> {
        if let Some(filename) = self
            .modules
            .get(name)
            .filter(|entry| entry.curr.is_some())
            .and_then(|entry| entry.source_path.as_ref())
        {
            return Some(filename);
        }

        // We return a reference to a static value because the borrow must
        // outlive the returned reference. Callers that need an owned value
        // reconstruct it.
        if self.preloaded_set.contains(name) {
            return Some(LoadedFilename::preloaded_ref());
        }
        None
    }

    /// Register `name` as an ERTS preloaded module.
    ///
    /// OTP loads the modules in `erts/preloaded/src/` before `code_server`
    /// starts and reports them via `code:all_loaded/0` with `{M, preloaded}`.
    /// DREAM intercepts their BIFs natively without loading a `.beam`, so they
    /// are never passed through `load_module/2`. Registering them here makes
    /// `code:is_loaded/1` and `code:all_loaded/0` report them correctly. OTP
    /// marks every preloaded module sticky as part of the same startup insert.
    pub fn register_preloaded(&mut self, name: Atom) {
        self.sticky_modules.insert(name.clone());
        self.preloaded_set.insert(name);
    }

    /// Iterator over all module names registered as ERTS preloaded.
    ///
    /// Used by `code:all_loaded/0` to include preloaded modules in the result
    /// even when they have no `curr` code-server entry.
    pub fn preloaded_names(&self) -> impl Iterator<Item = &Atom> {
        self.preloaded_set.iter()
    }

    /// Whether `name` is registered as an ERTS preloaded module.
    ///
    /// Used by `erlang:get_module_info/{1,2}` to answer correctly for a
    /// natively-dispatched preloaded module (`erlang`, `init`, ...) that has no
    /// `DreamModule` in the module table or `curr` slot: OTP reports
    /// `module_loaded(erlang)` as `true` and `get_module_info(erlang, _)` as a
    /// real answer, so DREAM must not raise `badarg` for the same query.
    pub fn is_preloaded(&self, name: &Atom) -> bool {
        self.preloaded_set.contains(name)
    }

    /// Record a filesystem path as the loaded-from filename for the current
    /// generation of `name`.
    ///
    /// Called by `ensure_loaded` after a successful on-disk load so that
    /// `code:is_loaded/1` can return the absolute path (a charlist).
    pub fn set_source_path(&mut self, name: &Atom, path: PathBuf) {
        self.set_loaded_filename(name, LoadedFilename::Path(path));
    }

    /// Record the loaded-from filename for the current generation of `name`,
    /// preserving the OTP term type (charlist path vs. atom).
    ///
    /// Called by the `code:load_binary/3` intercept, whose `Filename` argument
    /// may be either a charlist or an atom (for example the `cover` tool's
    /// `cover_compiled`). OTP records `File` verbatim in the module database;
    /// this preserves the distinction so `code:which/1` reports an atom for an
    /// atom filename.
    pub fn set_loaded_filename(&mut self, name: &Atom, filename: LoadedFilename) {
        if let Some(entry) = self.modules.get_mut(name) {
            entry.source_path = Some(filename);
        }
    }

    /// Iterator over all registered module entries.
    pub fn iter(&self) -> impl Iterator<Item = (&Atom, &ModuleEntry)> {
        self.modules.iter()
    }

    /// Number of module names with any current, old, or pending generation.
    pub fn len(&self) -> usize {
        self.modules.len()
    }

    /// True if no module has a current, old, or pending generation.
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// Snapshot the loaded module table for crashdump capture.
    ///
    /// Returns one [`ModuleSnapshot`] per module with a callable generation.
    /// Pending first loads are excluded because their code is not loaded yet.
    /// Both `curr` and `old` sizes are included when present so the dump mirrors
    /// OTP's "Current size" / "Old size" distinction in its `=mod:<name>`
    /// section.
    ///
    /// The instruction count is used to approximate the code size in bytes:
    /// each IR instruction is 1 word (8 bytes on 64-bit). This is a rough
    /// upper bound (IR instructions are larger than BEAM's compact format) but
    /// it gives operators a meaningful relative size signal rather than `null`.
    pub fn module_snapshot(&self) -> Vec<ModuleSnapshot> {
        let mut out = Vec::with_capacity(self.modules.len());
        for entry in self.modules.values() {
            let old_is_resident = self.has_old_code(&entry.name);
            if entry.curr.is_none() && !old_is_resident {
                continue;
            }
            let name = entry.name.as_str().to_owned();
            // Approximate current code size in bytes: each IR instruction is
            // one machine word (8 bytes on the target 64-bit host).
            let current_size_bytes = entry
                .curr
                .as_ref()
                .map(|dm| (dm.instructions.len() * std::mem::size_of::<usize>()) as u64);
            let old_size_bytes = old_is_resident
                .then_some(entry.old.as_ref())
                .flatten()
                .map(|dm| (dm.instructions.len() * std::mem::size_of::<usize>()) as u64);
            out.push(ModuleSnapshot {
                name,
                current_size_bytes,
                old_size_bytes,
            });
        }
        out
    }

    // -----------------------------------------------------------------------
    // Purge operations
    // -----------------------------------------------------------------------

    /// Close entry to one old callable generation before process-code scan.
    ///
    /// The returned token is the sole authority to abort or complete this
    /// attempt. A local fun resolution that reaches the old logical identity
    /// while this state is pending receives a wakeable retry instead of a
    /// lease, matching OTP's pending-purger suspension protocol.
    #[doc(hidden)]
    pub fn prepare_old_callable_purge(&mut self, name: &Atom) -> PrepareCallablePurge {
        self.reconcile_abandoned_hard_purge(name);
        let Some(entry) = self.modules.get(name) else {
            return PrepareCallablePurge::NoOldGeneration;
        };
        let Some(old) = entry.callable_old.as_ref() else {
            return PrepareCallablePurge::NoOldGeneration;
        };
        match old {
            CallableOldGeneration::PurgeKilling { control, .. } => {
                return PrepareCallablePurge::AlreadyKilling(CallableGenerationRetry {
                    resolution: control.resolution.subscribe(),
                    control: Arc::clone(control),
                });
            }
            CallableOldGeneration::PurgePending { control, .. } if control.current().is_none() => {
                return PrepareCallablePurge::AlreadyPending(CallableGenerationRetry {
                    resolution: control.resolution.subscribe(),
                    control: Arc::clone(control),
                });
            }
            _ => {}
        }
        let Some(attempt) = self.callable_purge_attempt.issue() else {
            return PrepareCallablePurge::AttemptIdentityExhausted;
        };
        let code_server = self.code_server_identity();
        let entry = self
            .modules
            .get_mut(name)
            .expect("the observed old callable generation remains installed");
        let old = entry
            .callable_old
            .take()
            .expect("the observed old callable generation remains installed");
        let record = match old {
            CallableOldGeneration::Old(record) => record,
            CallableOldGeneration::PurgePending {
                record, control, ..
            } if control.current() == Some(CallablePurgeResolution::Aborted) => record,
            other => {
                let pending = match &other {
                    CallableOldGeneration::PurgePending { control, .. } => {
                        PrepareCallablePurge::AlreadyPending(CallableGenerationRetry {
                            resolution: control.resolution.subscribe(),
                            control: Arc::clone(control),
                        })
                    }
                    CallableOldGeneration::PurgeKilling { control, .. } => {
                        PrepareCallablePurge::AlreadyKilling(CallableGenerationRetry {
                            resolution: control.resolution.subscribe(),
                            control: Arc::clone(control),
                        })
                    }
                    CallableOldGeneration::Old(_) => {
                        unreachable!("an observed old generation matched above")
                    }
                };
                entry.callable_old = Some(other);
                return pending;
            }
        };
        let generation = record.identity.generation;
        let control = Arc::new(CallablePurgeControl::new());
        entry.callable_old = Some(CallableOldGeneration::PurgePending {
            record,
            attempt,
            control: Arc::clone(&control),
        });
        PrepareCallablePurge::Prepared(CallablePurgeToken {
            module: name.clone(),
            code_server,
            generation,
            attempt,
            control,
        })
    }

    /// Reopen an exact pending old generation after a false process-code scan.
    #[doc(hidden)]
    pub fn abort_old_callable_purge(
        &mut self,
        token: CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        self.validate_callable_purge_server(&token)?;
        let entry = self
            .modules
            .get_mut(&token.module)
            .ok_or(CallablePurgeTokenError::Stale)?;
        let pending = entry
            .callable_old
            .take()
            .ok_or(CallablePurgeTokenError::Stale)?;
        match pending {
            CallableOldGeneration::PurgePending {
                record,
                attempt,
                control,
            } if record.identity.generation == token.generation && attempt == token.attempt => {
                if !Arc::ptr_eq(&control, &token.control) {
                    entry.callable_old = Some(CallableOldGeneration::PurgePending {
                        record,
                        attempt,
                        control,
                    });
                    return Err(CallablePurgeTokenError::Stale);
                }
                control.resolve(CallablePurgeResolution::Aborted);
                entry.callable_old = Some(CallableOldGeneration::Old(record));
                Ok(())
            }
            other => {
                entry.callable_old = Some(other);
                Err(CallablePurgeTokenError::Stale)
            }
        }
    }

    /// Retire an exact pending old generation after process-code scan.
    #[doc(hidden)]
    pub fn complete_old_callable_purge(
        &mut self,
        token: CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        self.validate_callable_purge_server(&token)?;
        let matches = self
            .modules
            .get(&token.module)
            .and_then(|entry| entry.callable_old.as_ref())
            .is_some_and(|old| match old {
                CallableOldGeneration::PurgePending {
                    record,
                    attempt,
                    control,
                }
                | CallableOldGeneration::PurgeKilling {
                    record,
                    attempt,
                    control,
                } => {
                    record.identity.generation == token.generation
                        && *attempt == token.attempt
                        && Arc::ptr_eq(control, &token.control)
                        && control.current().is_none()
                }
                CallableOldGeneration::Old(_) => false,
            });
        if !matches {
            return Err(CallablePurgeTokenError::Stale);
        }
        self.clear_old_generation(&token.module, CallablePurgeResolution::Completed);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn complete_old_callable_purge_for_test(&mut self, name: &Atom) {
        match self.prepare_old_callable_purge(name) {
            PrepareCallablePurge::Prepared(token) => self
                .complete_old_callable_purge(token)
                .expect("a test purge completes its exact prepared attempt"),
            PrepareCallablePurge::NoOldGeneration => {}
            other => panic!("a test purge must prepare or find no old slot: {other:?}"),
        }
    }

    /// Claim an exact pending attempt before the first hard-purge kill.
    ///
    /// The claim is serialized with rollback and publication under the code
    /// server mutex. Once claimed, dropping the token cannot reopen admission.
    #[doc(hidden)]
    pub fn claim_hard_callable_purge(
        &mut self,
        token: &CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        self.validate_callable_purge_server(token)?;
        let entry = self
            .modules
            .get_mut(&token.module)
            .ok_or(CallablePurgeTokenError::Stale)?;
        let old = entry
            .callable_old
            .take()
            .ok_or(CallablePurgeTokenError::Stale)?;
        match old {
            CallableOldGeneration::PurgePending {
                record,
                attempt,
                control,
            } if record.identity.generation == token.generation
                && attempt == token.attempt
                && Arc::ptr_eq(&control, &token.control)
                && control.claim_killing() =>
            {
                entry.callable_old = Some(CallableOldGeneration::PurgeKilling {
                    record,
                    attempt,
                    control,
                });
                Ok(())
            }
            other => {
                entry.callable_old = Some(other);
                Err(CallablePurgeTokenError::Stale)
            }
        }
    }

    /// Verify that a parked scan still belongs to the exact pending attempt.
    ///
    /// This is a non-consuming observation for purge orchestration. It does not
    /// grant terminal authority and cannot reopen or retire the old slot.
    #[doc(hidden)]
    pub fn validate_pending_callable_purge(
        &self,
        token: &CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        self.validate_callable_purge_server(token)?;
        let matches = self
            .modules
            .get(&token.module)
            .and_then(|entry| entry.callable_old.as_ref())
            .is_some_and(|old| {
                matches!(
                    old,
                    CallableOldGeneration::PurgePending {
                        record,
                        attempt,
                        control,
                    } if record.identity.generation == token.generation
                        && *attempt == token.attempt
                        && Arc::ptr_eq(control, &token.control)
                        && control.current().is_none()
                )
            });
        if matches {
            Ok(())
        } else {
            Err(CallablePurgeTokenError::Stale)
        }
    }

    /// Verify that the exact hard-purge claim still owns the old slot.
    #[doc(hidden)]
    pub fn validate_killing_callable_purge(
        &self,
        token: &CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        self.validate_callable_purge_server(token)?;
        let matches = self
            .modules
            .get(&token.module)
            .and_then(|entry| entry.callable_old.as_ref())
            .is_some_and(|old| {
                matches!(
                    old,
                    CallableOldGeneration::PurgeKilling {
                        record,
                        attempt,
                        control,
                    } if record.identity.generation == token.generation
                        && *attempt == token.attempt
                        && Arc::ptr_eq(control, &token.control)
                        && control.current().is_none()
                )
            });
        if matches {
            Ok(())
        } else {
            Err(CallablePurgeTokenError::Stale)
        }
    }

    fn validate_callable_purge_server(
        &self,
        token: &CallablePurgeToken,
    ) -> Result<(), CallablePurgeTokenError> {
        if token.code_server != self.code_server_identity() {
            return Err(CallablePurgeTokenError::ForeignCodeServer);
        }
        Ok(())
    }

    fn reconcile_abandoned_hard_purge(&mut self, name: &Atom) {
        let completed = self
            .modules
            .get(name)
            .and_then(|entry| entry.callable_old.as_ref())
            .is_some_and(|old| {
                matches!(
                    old,
                    CallableOldGeneration::PurgeKilling { control, .. }
                        if control.current() == Some(CallablePurgeResolution::Completed)
                ) && !old.has_live_leases()
            });
        if completed {
            self.clear_old_generation(name, CallablePurgeResolution::Completed);
        }
    }

    fn clear_old_generation(&mut self, name: &Atom, resolution: CallablePurgeResolution) {
        let remove_entry = self.modules.get_mut(name).is_some_and(|entry| {
            entry.old = None;
            entry.info_old = None;
            entry.source_path_old = None;
            if let Some(old) = entry.callable_old.take() {
                match old {
                    CallableOldGeneration::PurgePending { control, .. }
                    | CallableOldGeneration::PurgeKilling { control, .. } => {
                        control.resolve(resolution);
                    }
                    CallableOldGeneration::Old(_) => {}
                }
            }
            if let Some(nif) = &mut entry.nif_old {
                nif.unlink_resource_types();
            }
            entry.nif_old = None;
            if entry.native_generation_old.is_none()
                && let Some(record) = &entry.native_generation_record_old
            {
                record.abandon_prepared();
            }
            if let Some(seal) = entry.native_generation_old.take()
                && seal
                    .record
                    .transition(CommittedGenerationLifecycle::Purging)
            {
                let _ = seal
                    .record
                    .transition(CommittedGenerationLifecycle::Retired);
            }
            entry.native_generation_record_old = None;
            entry.debug_assert_callable_pairing();
            !entry.has_generation()
        });
        if remove_entry {
            self.modules.remove(name);
        }
    }
}

impl Default for CodeServer {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Hard-purge kill primitive
// ---------------------------------------------------------------------------

/// Send a `kill` exit signal to each pid holding a live frame in the old module
/// generation.
///
/// The interpreter-layer purge orchestrator computes `pids_in_old` with a
/// per-process `check_process_code` frame scan. This function accepts that
/// already-decided set and only delivers the signals.
///
/// Each kill is `Signal::Exit { reason: ExitReason::Kill, link_exit: false }`,
/// pushed via `Process::push_signal`; the interpreter converts `kill` to reason
/// `killed` when it drains the signal queue. Bystander processes (not in the
/// set) are untouched.
///
/// This mirrors OTP's `erts_code_purger` hard-purge path: after the per-process
/// scan flags the holders, it sends each an exit signal.
///
/// # Panics
///
/// Never panics in practice: the internal
/// `Atom::from_utf8(b"nonode@nohost").expect(...)` only fails if that fixed
/// ASCII literal exceeded the atom table's 255-codepoint cap, which it does
/// not.
pub fn kill_pids_in_old(processes: &mut ProcessTable, pids_in_old: &[dreamvm_term::Pid]) {
    use dreamvm_resources::cross_sched::CrossSchedSignal;
    use dreamvm_term::{OffHeapTerm, Pid, Term};

    // Hard purge originates from the code server rather than a user process.
    let from_atom = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("static atom is valid");
    let from_pid = Pid::external(ErlPid::new(from_atom, 0, 0, 0));
    let kill_term = Term::atom(Atom::known("kill"));

    for pid in pids_in_old {
        if pid.local_parts(processes.identity_domain()).is_none() {
            continue;
        }
        // The old-frame holder may live on another scheduler (or have migrated
        // since its CPC verdict). Route the exit through the same consuming
        // exact-route seam as linked exits before trying the resident table.
        let routed = CrossSchedSignal::Exit {
            target: pid.clone(),
            from: from_pid.clone(),
            reason: OffHeapTerm::detach(&kill_term),
            link_exit: false,
            priority: false,
        };
        if processes.try_route_cross_sched(routed) {
            continue;
        }

        let signal = Signal::Exit {
            from: from_pid.clone(),
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        };

        if let Some(proc) = processes.get_mut(pid) {
            proc.push_signal(signal);
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{AtomLowerer, DreamModule, FunctionIr, Label};
    use dreamvm_loader::ModuleRepr;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::{MagicPayload, OffHeapTerm, Term, VmIdentityDomain};
    use erly_symbols::Atom;

    struct NoopNativeCodeFactory;

    struct NoopNativeCodeLifecycle;

    struct FirstBatchResource;

    struct ExistingBatchResource;

    struct ConflictingBatchResource;

    impl dreamvm_native_code::NativeCodeServiceBackendFactory for NoopNativeCodeFactory {
        fn build(
            &self,
            _plan: Arc<dreamvm_native_code::VmNativeTextPlan>,
            _witness: dreamvm_native_code::NativeCodeBackendWitness,
        ) -> Box<dyn dreamvm_native_code::NativeCodeServiceLifecycle> {
            Box::new(NoopNativeCodeLifecycle)
        }
    }

    impl dreamvm_native_code::NativeCodeServiceLifecycle for NoopNativeCodeLifecycle {
        fn begin_close(&self) {}
    }

    fn native_text_plan() -> dreamvm_native_code::VmNativeTextPlan {
        let runtime = dreamvm_native_code::RuntimeIdentity {
            otp_release: "28".to_owned(),
            runtime_profile: "generation-seal-test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::Fingerprint::new([1; 32]),
            bif_abi: dreamvm_native_code::Fingerprint::new([2; 32]),
        };
        dreamvm_native_code::VmNativeTextPlanExpectation::new(runtime.clone(), BTreeSet::new())
            .bind_runtime("28", "generation-seal-test", BTreeMap::new())
            .finalize(BTreeSet::new(), runtime.helper_abi, runtime.bif_abi)
            .expect("exact test runtime produces a native-text plan")
    }

    fn native_code_server() -> (CodeServer, dreamvm_native_code::NativeCodeServiceOwner) {
        let factory = dreamvm_native_code::NativeCodeServiceFactory::new(NoopNativeCodeFactory);
        let mut owner = factory.build(native_text_plan());
        let grant = owner
            .take_code_server_grant()
            .expect("one owner has one code-server construction grant");
        (CodeServer::new_with_native_code(grant), owner)
    }

    fn bound_resource_set<T: Send + Sync + 'static>(
        server: &CodeServer,
        module: &'static str,
        name: &'static str,
    ) -> Arc<dreamvm_resources::NativeResourceSet> {
        let mut transaction =
            dreamvm_resources::NativeResourceTransaction::new(module, "generation-seal-test");
        transaction
            .register(dreamvm_resources::NativeResourceRegistration::new::<T>().with_name(name))
            .expect("test resource registration is unique within its set");
        Arc::new(
            transaction
                .finish()
                .bind_to_domain(server.native_resource_domain(), module),
        )
    }

    fn publish_staged_generation(
        server: &mut CodeServer,
        module: Arc<DreamModule>,
        info: LoadedModuleInfo,
    ) -> GenerationSealCompletion {
        let token = server
            .stage_module(module, info, None)
            .expect("test candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("test candidate commits with an exact receipt");
        server
            .finish_generation_publication(receipt)
            .expect("exact postcommit receipt seals")
    }

    fn make_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    struct TableLowerer<'a>(&'a AtomTable);

    impl AtomLowerer for TableLowerer<'_> {
        fn lower_atom(&self, atom: &Atom) -> dreamvm_term::AtomIndex {
            self.0.intern(atom.as_str()).expect("atom table cap")
        }
    }

    fn make_module_with_md5(name: &str, md5_byte: u8) -> (Arc<DreamModule>, LoadedModuleInfo) {
        let atom = make_atom(name);
        // Build a minimal DreamModule so the registry has something to store.
        let at = AtomTable::default();
        let idx = at.intern(name).expect("intern");
        let mut dm = DreamModule::with_defaults(
            idx.clone(),
            vec![FunctionIr {
                name: idx,
                arity: 0,
                entry: Label(1),
            }],
            vec![],
            dreamvm_ir::LabelOffsets::new(),
        );
        dm.metadata.md5 = [md5_byte; 16];
        dm.metadata.source_identity =
            dreamvm_ir::BeamSourceIdentity::RawBeam(dreamvm_ir::RawBeamSha256::new([md5_byte; 32]));
        let dm = Arc::new(dm);
        let info = LoadedModuleInfo {
            name: atom,
            md5: [md5_byte; 16],
            on_load: None,
        };
        (dm, info)
    }

    fn make_module(name: &str) -> (Arc<DreamModule>, LoadedModuleInfo) {
        make_module_with_md5(name, 0)
    }

    struct HostileModuleMetadata {
        drops: Arc<AtomicUsize>,
        panic_payload_drops: Arc<AtomicUsize>,
    }

    struct HostileModulePanicPayload(Arc<AtomicUsize>);

    impl Drop for HostileModulePanicPayload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Drop for HostileModuleMetadata {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            std::panic::panic_any(HostileModulePanicPayload(Arc::clone(
                &self.panic_payload_drops,
            )));
        }
    }

    struct HostileModuleFixture {
        module: Arc<DreamModule>,
        info: LoadedModuleInfo,
        weak: [Weak<HostileModuleMetadata>; 2],
        drops: Arc<AtomicUsize>,
        panic_payload_drops: Arc<AtomicUsize>,
    }

    fn make_hostile_module(name: &str) -> HostileModuleFixture {
        let (module, info) = make_module(name);
        let drops = Arc::new(AtomicUsize::new(0));
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let first = Arc::new(HostileModuleMetadata {
            drops: Arc::clone(&drops),
            panic_payload_drops: Arc::clone(&panic_payload_drops),
        });
        let second = Arc::new(HostileModuleMetadata {
            drops: Arc::clone(&drops),
            panic_payload_drops: Arc::clone(&panic_payload_drops),
        });
        let weak = [Arc::downgrade(&first), Arc::downgrade(&second)];
        let vm = VmIdentityDomain::new();
        let attributes = OffHeapTerm::detach(&Term::tuple(vec![
            Term::magic_reference(vm.mint_ref_words(&[91]).unwrap(), MagicPayload::new(first)),
            Term::magic_reference(vm.mint_ref_words(&[92]).unwrap(), MagicPayload::new(second)),
        ]));
        let mut module = Arc::try_unwrap(module).expect("the synthetic module is unaliased");
        module.metadata.attributes = Some(attributes);
        HostileModuleFixture {
            module: Arc::new(module),
            info,
            weak,
            drops,
            panic_payload_drops,
        }
    }

    #[test]
    fn unadmitted_synthetic_module_contains_hostile_magic_metadata() {
        let HostileModuleFixture {
            module,
            info: _,
            weak,
            drops,
            panic_payload_drops,
        } = make_hostile_module("unadmitted_hostile_metadata");
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(module))).is_ok());
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert!(weak.iter().all(|program| program.upgrade().is_none()));
    }

    #[test]
    fn staged_abort_contains_hostile_magic_metadata_and_removes_candidate() {
        let mut server = CodeServer::new();
        let HostileModuleFixture {
            module,
            info,
            weak,
            drops,
            panic_payload_drops,
        } = make_hostile_module("aborted_hostile_metadata");
        let name = info.name.clone();
        let token = server
            .stage_module(module, info, None)
            .expect("the synthetic hostile module stages");
        assert!(server.pending_module(&name).is_some());
        server
            .abort_staged_module(token)
            .expect("the exact staged candidate aborts");
        assert!(server.pending_module(&name).is_none());
        assert!(!server.is_registered(&name));
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert!(weak.iter().all(|program| program.upgrade().is_none()));
    }

    #[test]
    fn old_retirement_contains_hostile_magic_metadata_and_preserves_current() {
        let mut server = CodeServer::new();
        let HostileModuleFixture {
            module: hostile,
            info: hostile_info,
            weak,
            drops,
            panic_payload_drops,
        } = make_hostile_module("retired_hostile_metadata");
        let name = hostile_info.name.clone();
        assert_eq!(
            server.load_module(hostile, hostile_info),
            LoadResult::Loaded
        );
        let (replacement, replacement_info) = make_module("retired_hostile_metadata");
        let replacement_alias = Arc::clone(&replacement);
        assert_eq!(
            server.load_module(replacement, replacement_info),
            LoadResult::Upgraded
        );
        assert!(server.has_old_code(&name));
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        server.complete_old_callable_purge_for_test(&name);
        assert!(!server.has_old_code(&name));
        assert!(Arc::ptr_eq(
            &server
                .lookup_current(&name)
                .expect("the replacement current survives old retirement"),
            &replacement_alias
        ));
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert!(weak.iter().all(|program| program.upgrade().is_none()));
    }

    #[test]
    fn no_store_commit_and_raw_compatibility_load_mint_no_seal() {
        let mut server = CodeServer::new();
        let (module, info) = make_module("no_native_store");
        let token = server
            .stage_module(Arc::clone(&module), info.clone(), None)
            .expect("candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("interpreter commit succeeds without a native service");
        assert_eq!(
            server
                .finish_generation_publication(receipt)
                .expect("disabled receipt is terminal"),
            GenerationSealCompletion::NativeServiceDisabled
        );
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current,),
            None
        );

        let (replacement, replacement_info) = make_module("no_native_store");
        assert_eq!(
            server.load_module(replacement, replacement_info),
            LoadResult::Upgraded
        );
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current,),
            None,
            "the raw compatibility API cannot mint a generation seal"
        );
    }

    #[test]
    fn abandoned_postcommit_receipt_terminalizes_the_code_server_owned_record() {
        let (mut server, _owner) = native_code_server();
        let (module, info) = make_module("abandoned_seal");
        let token = server
            .stage_module(module, info.clone(), None)
            .expect("candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("candidate commits");
        let record = receipt.records[0].record.clone();
        drop(receipt);
        assert!(server.lookup_current(&info.name).is_some());
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current,),
            None
        );
        let record = record
            .upgrade()
            .expect("the exact committed generation remains code-server-owned");
        assert_eq!(
            record
                .lifecycle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .state,
            GenerationRecordState::Abandoned,
            "receipt drop terminalizes the unissued native authority",
        );
    }

    #[test]
    fn same_arc_replacement_and_rollback_cannot_resurrect_a_receipt() {
        let (mut server, _owner) = native_code_server();
        let (module, info) = make_module("same_arc_aba");
        let token = server
            .stage_module(Arc::clone(&module), info.clone(), None)
            .expect("candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("candidate commits with an exact prepared record");
        let record = receipt.records[0]
            .record
            .upgrade()
            .expect("the committed entry owns the prepared record");

        assert_eq!(
            server.load_module(Arc::clone(&module), info.clone()),
            LoadResult::Upgraded,
            "the same Arc can occupy a later interpreter generation",
        );
        assert_eq!(
            record
                .lifecycle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .state,
            GenerationRecordState::Abandoned,
            "replacement terminalizes the earlier unissued record",
        );
        assert_eq!(
            server.rollback_to_old(&info.name),
            RollbackResult::RolledBack,
        );
        assert!(
            server
                .lookup_current(&info.name)
                .is_some_and(|current| Arc::ptr_eq(&current, &module))
        );
        assert_eq!(
            server.finish_generation_publication(receipt),
            Err(GenerationSealError::StaleGeneration {
                module: info.name.clone(),
            }),
            "module identity and current position cannot defeat record-state revalidation",
        );
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current),
            None,
        );
    }

    // Callable-generation authority

    fn local_closure(module: &DreamModule, digest: u8) -> FunClosure {
        FunClosure {
            module: module.name.clone(),
            function: module.name.clone(),
            arity: 0,
            fun_label: 1,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: Some(Box::new([digest; 16])),
            kind: dreamvm_term::FunKind::Local,
            creator: None,
        }
    }

    #[test]
    fn publication_mints_a_private_callable_record_and_lease() {
        let mut server = CodeServer::new();
        let (module, info) = make_module_with_md5("callable_publish", 4);
        let name = info.name.clone();
        assert_eq!(
            server.load_module(Arc::clone(&module), info),
            LoadResult::Loaded
        );
        let snapshot = server
            .callable_generation_snapshot(&name, ModuleGeneration::Current)
            .expect("publication installs one callable record");
        assert_eq!(snapshot.lifecycle, CallableGenerationLifecycle::Current);
        assert_eq!(snapshot.live_leases, 0);
        let lease = match server.admit_local_fun(&local_closure(&module, 4)) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("published local fun must be callable: {other:?}"),
        };
        assert!(std::ptr::eq(lease.module(), module.as_ref()));
        assert_eq!(
            server
                .callable_generation_snapshot(&name, ModuleGeneration::Current)
                .expect("current record survives")
                .live_leases,
            1
        );
    }

    #[test]
    fn identical_byte_reload_resolves_current_first_with_distinct_identities() {
        let mut server = CodeServer::new();
        let (old, old_info) = make_module_with_md5("callable_identical", 7);
        let (current, current_info) = make_module_with_md5("callable_identical", 7);
        let name = old_info.name.clone();
        server.load_module(Arc::clone(&old), old_info);
        let old_identity = server
            .callable_generation_snapshot(&name, ModuleGeneration::Current)
            .expect("first publication");
        server.load_module(Arc::clone(&current), current_info);
        let current_identity = server
            .callable_generation_snapshot(&name, ModuleGeneration::Current)
            .expect("second publication");
        assert_eq!(old_identity.code_server, current_identity.code_server);
        assert_ne!(old_identity.generation, current_identity.generation);
        let lease = match server.admit_local_fun(&local_closure(&old, 7)) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("identical current bytes must win: {other:?}"),
        };
        assert!(std::ptr::eq(lease.module(), current.as_ref()));
        assert!(!std::ptr::eq(lease.module(), old.as_ref()));
    }

    #[test]
    fn old_code_scan_identity_distinguishes_same_arc_and_foreign_callable_records() {
        let mut server = CodeServer::new();
        let (shared, first_info) = make_module_with_md5("callable_cpc_identity", 7);
        let name = first_info.name.clone();
        server.load_module(Arc::clone(&shared), first_info);
        let old_lease = match server.admit_local_fun(&local_closure(&shared, 7)) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("first generation must admit: {other:?}"),
        };
        let (_, second_info) = make_module_with_md5("callable_cpc_identity", 7);
        server.load_module(Arc::clone(&shared), second_info);
        let current_lease = match server.admit_local_fun(&local_closure(&shared, 7)) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("identical current generation must admit first: {other:?}"),
        };
        let scan = server
            .old_code_scan_identity(&name)
            .expect("the first generation remains the old CPC target");
        assert!(scan.matches_callable_lease(&old_lease));
        assert!(
            !scan.matches_callable_lease(&current_lease),
            "the same DreamModule Arc does not collapse two generation records",
        );

        let mut foreign = CodeServer::new();
        let (_, foreign_info) = make_module_with_md5("callable_cpc_identity", 7);
        foreign.load_module(Arc::clone(&shared), foreign_info);
        let foreign_lease = match foreign.admit_local_fun(&local_closure(&shared, 7)) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("foreign server generation must admit locally: {other:?}"),
        };
        assert!(
            !scan.matches_callable_lease(&foreign_lease),
            "a shared module Arc cannot cross code-server generation authority",
        );
    }

    #[test]
    fn pending_purge_refuses_new_old_leases_then_abort_and_complete_wake_retry() {
        let mut server = CodeServer::new();
        let (old, old_info) = make_module_with_md5("callable_purge", 1);
        let (current, current_info) = make_module_with_md5("callable_purge", 2);
        let name = old_info.name.clone();
        server.load_module(Arc::clone(&old), old_info);
        server.load_module(current, current_info);
        let closure = local_closure(&old, 1);

        let first = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("old generation must prepare: {other:?}"),
        };
        let stale_first = CallablePurgeToken {
            module: first.module.clone(),
            code_server: first.code_server,
            generation: first.generation,
            attempt: first.attempt,
            control: Arc::clone(&first.control),
        };
        let retry = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Pending(retry) => retry,
            other => panic!("pending purge must refuse a fresh lease: {other:?}"),
        };
        assert_eq!(retry.current_resolution(), None);
        server
            .abort_old_callable_purge(first)
            .expect("the exact attempt aborts");
        assert_eq!(
            retry.current_resolution(),
            Some(CallablePurgeResolution::Aborted)
        );
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::Callable(_)
        ));

        let second = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("restored old generation must prepare again: {other:?}"),
        };
        assert_eq!(
            server.complete_old_callable_purge(stale_first),
            Err(CallablePurgeTokenError::Stale),
            "the earlier token cannot terminate a later attempt"
        );
        let retry = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Pending(retry) => retry,
            other => panic!("the second attempt closes entry: {other:?}"),
        };
        server
            .complete_old_callable_purge(second)
            .expect("the exact second attempt completes");
        assert_eq!(
            retry.current_resolution(),
            Some(CallablePurgeResolution::Completed)
        );
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::Unloaded
        ));
    }

    #[test]
    fn abandoned_pending_purge_token_reopens_admission_without_a_module_owner() {
        let mut server = CodeServer::new();
        let (old, old_info) = make_module_with_md5("callable_abandoned_scan", 1);
        let (current, current_info) = make_module_with_md5("callable_abandoned_scan", 2);
        let name = old_info.name.clone();
        server.load_module(Arc::clone(&old), old_info);
        server.load_module(current, current_info);
        let closure = local_closure(&old, 1);
        let token = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("old generation must prepare: {other:?}"),
        };
        let retry = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Pending(retry) => retry,
            other => panic!("scan overlap must suspend: {other:?}"),
        };
        drop(token);
        assert_eq!(
            retry.current_resolution(),
            Some(CallablePurgeResolution::Aborted)
        );
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::Callable(_)
        ));
        let reconciled = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("a later attempt reconciles the abandoned scan: {other:?}"),
        };
        server
            .abort_old_callable_purge(reconciled)
            .expect("the reconciled attempt remains usable");
    }

    #[test]
    fn token_drop_races_keep_pending_reopenable_and_hard_claim_closed() {
        use std::sync::{Barrier, Mutex, mpsc};

        let mut initial = CodeServer::new();
        let (old, old_info) = make_module_with_md5("callable_drop_race", 1);
        let (current, current_info) = make_module_with_md5("callable_drop_race", 2);
        let name = old_info.name.clone();
        initial.load_module(Arc::clone(&old), old_info);
        initial.load_module(current, current_info);
        let closure = local_closure(&old, 1);
        let server = Arc::new(Mutex::new(initial));

        let pending_token = match server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .prepare_old_callable_purge(&name)
        {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("old generation must prepare: {other:?}"),
        };
        let pending_start = Arc::new(Barrier::new(3));
        let (pending_send, pending_receive) = mpsc::sync_channel(1);
        std::thread::scope(|scope| {
            let start = Arc::clone(&pending_start);
            scope.spawn(move || {
                start.wait();
                drop(pending_token);
            });
            let start = Arc::clone(&pending_start);
            let server = Arc::clone(&server);
            let old = Arc::clone(&old);
            scope.spawn(move || {
                start.wait();
                let admission = server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .admit_local_fun(&local_closure(&old, 1));
                pending_send
                    .send(admission)
                    .expect("pending race observation receiver remains live");
            });
            pending_start.wait();
        });
        match pending_receive
            .recv()
            .expect("pending race produces one observation")
        {
            CallableGenerationAdmission::Callable(lease) => drop(lease),
            CallableGenerationAdmission::Pending(retry) => assert_eq!(
                retry.current_resolution(),
                Some(CallablePurgeResolution::Aborted),
                "a retry observed before token drop wakes to the abort terminal",
            ),
            other => panic!("pending token drop cannot close old admission: {other:?}"),
        }
        assert!(matches!(
            server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .admit_local_fun(&closure),
            CallableGenerationAdmission::Callable(_)
        ));

        let retained = match server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admit_local_fun(&closure)
        {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("restored old generation must admit: {other:?}"),
        };
        let killing_token = {
            let mut server = server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let token = match server.prepare_old_callable_purge(&name) {
                PrepareCallablePurge::Prepared(token) => token,
                other => panic!("restored old generation must prepare: {other:?}"),
            };
            server
                .claim_hard_callable_purge(&token)
                .expect("the exact attempt claims before the drop race");
            token
        };
        let killing_start = Arc::new(Barrier::new(3));
        let (killing_send, killing_receive) = mpsc::sync_channel(1);
        std::thread::scope(|scope| {
            let start = Arc::clone(&killing_start);
            scope.spawn(move || {
                start.wait();
                drop(killing_token);
            });
            let start = Arc::clone(&killing_start);
            let server = Arc::clone(&server);
            let old = Arc::clone(&old);
            scope.spawn(move || {
                start.wait();
                let admission = server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .admit_local_fun(&local_closure(&old, 1));
                killing_send
                    .send(admission)
                    .expect("hard-claim race observation receiver remains live");
            });
            killing_start.wait();
        });
        match killing_receive
            .recv()
            .expect("hard-claim race produces one observation")
        {
            CallableGenerationAdmission::Unloaded => {}
            CallableGenerationAdmission::Pending(retry) => assert_eq!(
                retry.current_resolution(),
                Some(CallablePurgeResolution::Completed),
                "a retry observed before claimed-token drop wakes terminally closed",
            ),
            other => panic!("hard-claimed token drop must never reopen entry: {other:?}"),
        }
        assert!(matches!(
            server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .admit_local_fun(&closure),
            CallableGenerationAdmission::Unloaded
        ));
        drop(retained);
    }

    #[test]
    fn abandoned_hard_purge_retires_logically_then_reconciles_after_lease_drain() {
        let mut server = CodeServer::new();
        let (old, old_info) = make_module_with_md5("callable_abandoned_kill", 1);
        let (current, current_info) = make_module_with_md5("callable_abandoned_kill", 2);
        let name = old_info.name.clone();
        server.load_module(Arc::clone(&old), old_info);
        let old_path = LoadedFilename::Path(PathBuf::from("/old/callable_abandoned_kill.beam"));
        server.set_loaded_filename(&name, old_path.clone());
        server.load_module(current, current_info);
        let closure = local_closure(&old, 1);
        let lease = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("old generation admits before purge: {other:?}"),
        };
        let token = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("old generation must prepare: {other:?}"),
        };
        let retry = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Pending(retry) => retry,
            other => panic!("pending generation must return retry: {other:?}"),
        };
        server
            .claim_hard_callable_purge(&token)
            .expect("the exact attempt claims before any hard action");
        drop(token);

        assert_eq!(
            retry.current_resolution(),
            Some(CallablePurgeResolution::Completed),
            "coordinator teardown wakes waiters without reopening admission",
        );
        let retiring = server
            .callable_generation_snapshot(&name, ModuleGeneration::Old)
            .expect("a live lease keeps the retiring generation observable");
        assert_eq!(
            retiring.lifecycle,
            CallableGenerationLifecycle::PurgeRetiring
        );
        assert_eq!(retiring.live_leases, 1);
        assert!(server.has_old_code(&name));
        assert!(server.old_code_scan_identity(&name).is_some());
        assert!(!server.can_load(&name));
        assert!(matches!(
            server.prepare_old_callable_purge(&name),
            PrepareCallablePurge::AlreadyKilling(_)
        ));
        let (blocked, blocked_info) = make_module_with_md5("callable_abandoned_kill", 3);
        assert_eq!(
            server
                .stage_module(blocked, blocked_info, None)
                .expect_err("a live retiring generation keeps the old slot occupied"),
            StageModuleError::NotPurged {
                module: name.clone(),
            }
        );
        assert_eq!(
            server.rollback_to_old(&name),
            RollbackResult::PurgeInProgress
        );
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::Unloaded
        ));
        assert_eq!(
            server.entry(&name).unwrap().source_path_old.as_ref(),
            Some(&old_path),
            "retirement keeps old metadata until the last callable holder drains",
        );
        assert!(
            server
                .module_snapshot()
                .iter()
                .any(|module| module.name == name.as_str() && module.old_size_bytes.is_some())
        );

        drop(lease);
        assert!(!server.has_old_code(&name));
        assert!(server.old_code_scan_identity(&name).is_none());
        assert!(server.can_load(&name));
        assert_eq!(
            server.callable_generation_snapshot(&name, ModuleGeneration::Old),
            None,
        );
        assert!(matches!(
            server.prepare_old_callable_purge(&name),
            PrepareCallablePurge::NoOldGeneration
        ));
        assert!(server.entry(&name).unwrap().old.is_none());
        let (replacement, replacement_info) = make_module_with_md5("callable_abandoned_kill", 4);
        assert_eq!(
            server.load_module(replacement, replacement_info),
            LoadResult::Upgraded,
            "the first later load reconciles and reuses the drained old slot",
        );
    }

    #[test]
    fn abandoned_old_only_hard_purge_never_exposes_physical_retiring_code() {
        let mut server = CodeServer::new();
        let (old, old_info) = make_module_with_md5("callable_old_only_retiring", 1);
        let name = old_info.name.clone();
        server.load_module(Arc::clone(&old), old_info);
        let closure = local_closure(&old, 1);
        let lease = match server.admit_local_fun(&closure) {
            CallableGenerationAdmission::Callable(lease) => lease,
            other => panic!("the current generation admits before deletion: {other:?}"),
        };
        assert_eq!(server.delete_current(&name), DeleteResult::Deleted);
        let token = match server.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("the deleted generation must prepare: {other:?}"),
        };
        server
            .claim_hard_callable_purge(&token)
            .expect("the exact old-only attempt claims");
        drop(token);

        assert!(server.has_old_code(&name));
        assert_eq!(
            server
                .callable_generation_snapshot(&name, ModuleGeneration::Old)
                .expect("the lease keeps retiring code visible to CPC")
                .lifecycle,
            CallableGenerationLifecycle::PurgeRetiring,
        );
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::NoModule
        ));

        drop(lease);
        assert!(!server.has_old_code(&name));
        assert!(matches!(
            server.admit_local_fun(&closure),
            CallableGenerationAdmission::NoModule
        ));
    }

    #[test]
    fn raw_module_clones_and_other_code_servers_cannot_resurrect_authority() {
        let mut first = CodeServer::new();
        let second = CodeServer::new();
        let (old, old_info) = make_module_with_md5("callable_isolation", 1);
        let (current, current_info) = make_module_with_md5("callable_isolation", 2);
        let name = old_info.name.clone();
        first.load_module(Arc::clone(&old), old_info);
        first.load_module(current, current_info);
        let closure = local_closure(&old, 1);
        assert!(matches!(
            second.admit_local_fun(&closure),
            CallableGenerationAdmission::NoModule
        ));
        let token = match first.prepare_old_callable_purge(&name) {
            PrepareCallablePurge::Prepared(token) => token,
            other => panic!("old generation must prepare: {other:?}"),
        };
        first
            .complete_old_callable_purge(token)
            .expect("exact purge completes");
        assert!(Arc::strong_count(&old) >= 1, "the test retains a raw clone");
        assert!(matches!(
            first.admit_local_fun(&closure),
            CallableGenerationAdmission::Unloaded
        ));
    }

    #[test]
    fn retained_receipt_does_not_pin_a_torn_down_code_server_record() {
        let (mut server, owner) = native_code_server();
        let (module, info) = make_module("receipt_teardown");
        let token = server
            .stage_module(module, info, None)
            .expect("candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("candidate commits with an exact prepared record");
        let record = receipt.records[0].record.clone();

        drop(server);
        assert!(
            record.upgrade().is_none(),
            "the receipt carries only a weak one-shot reference",
        );
        drop(receipt);
        drop(owner);
    }

    #[test]
    fn abort_raw_commit_and_current_lookup_cannot_create_native_authority() {
        let (mut server, _owner) = native_code_server();
        let (aborted, aborted_info) = make_module("aborted_native_seal");
        let token = server
            .stage_module(aborted, aborted_info.clone(), None)
            .expect("candidate stages");
        server
            .abort_staged_module(token)
            .expect("exact staged token aborts");
        assert_eq!(
            server.committed_generation_snapshot(&aborted_info.name, ModuleGeneration::Current,),
            None
        );

        let (raw, raw_info) = make_module("raw_native_seal");
        assert_eq!(
            server.load_module(raw, raw_info.clone()),
            LoadResult::Loaded
        );
        let _current = server
            .lookup_current(&raw_info.name)
            .expect("raw compatibility load is callable to the interpreter");
        assert_eq!(
            server.committed_generation_snapshot(&raw_info.name, ModuleGeneration::Current,),
            None,
            "neither raw commit nor current lookup mints a seal"
        );
    }

    #[test]
    fn exact_postcommit_receipt_seals_once_and_retains_the_module_owner() {
        let (mut server, _owner) = native_code_server();
        let (module, info) = make_module("sealed_once");
        let exact_module = Arc::clone(&module);
        assert_eq!(
            publish_staged_generation(&mut server, module, info.clone()),
            GenerationSealCompletion::Sealed { generations: 1 }
        );
        let entry = server
            .entry(&info.name)
            .expect("generation remains current");
        let seal = entry
            .native_generation
            .as_ref()
            .expect("postcommit retained the sole seal");
        assert!(Arc::ptr_eq(&seal.record.module, &exact_module));
        assert_eq!(
            seal.record.snapshot(),
            CommittedGenerationSnapshot {
                state: Some(CommittedGenerationLifecycle::Current),
                revision: 1,
                revision_exhausted: false,
            }
        );
    }

    #[test]
    fn foreign_receipt_cannot_cross_equal_plan_vm_boundary() {
        let (mut first, _first_owner) = native_code_server();
        let (mut second, _second_owner) = native_code_server();
        let (first_module, first_info) = make_module("vm_local_seal");
        let token = first
            .stage_module(first_module, first_info.clone(), None)
            .expect("first candidate stages");
        let (_, foreign_receipt) = first
            .commit_staged_modules_for_publication(vec![token])
            .expect("first candidate commits");
        assert_eq!(
            second.finish_generation_publication(foreign_receipt),
            Err(GenerationSealError::ForeignReceipt)
        );
        assert_eq!(
            first.committed_generation_snapshot(&first_info.name, ModuleGeneration::Current,),
            None,
            "a foreign consume drops the prepared record without sealing it"
        );

        let _current = first
            .lookup_current(&first_info.name)
            .expect("interpreter generation remains current");
        assert_eq!(
            first.committed_generation_snapshot(&first_info.name, ModuleGeneration::Current,),
            None,
            "current lookup cannot reconstruct an abandoned generation receipt",
        );

        let (second_module, second_info) = make_module("vm_local_seal");
        publish_staged_generation(&mut second, second_module, second_info.clone());
        assert!(
            second
                .entry(&second_info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .is_some()
        );
    }

    #[test]
    fn generation_identity_exhaustion_is_typed_and_keeps_interpreter_commit() {
        let (mut server, _owner) = native_code_server();
        server.next_native_generation = u64::MAX;
        let (module, info) = make_module("generation_exhausted");
        let token = server
            .stage_module(module, info.clone(), None)
            .expect("candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![token])
            .expect("interpreter commit remains valid");
        assert_eq!(
            server
                .finish_generation_publication(receipt)
                .expect("exhaustion is a typed terminal"),
            GenerationSealCompletion::GenerationExhausted
        );
        assert!(server.lookup_current(&info.name).is_some());
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current,),
            None
        );
        assert_eq!(server.next_native_generation, u64::MAX);
    }

    #[test]
    fn duplicate_batch_fails_before_identity_reservation_or_interpreter_commit() {
        let (mut server, _owner) = native_code_server();
        let (module, info) = make_module("duplicate_batch");
        let token = server
            .stage_module(module, info.clone(), None)
            .expect("candidate stages");
        let duplicate = StagedModuleToken {
            module: token.module.clone(),
            code_server_id: token.code_server_id,
            generation: token.generation,
        };

        assert!(matches!(
            server.commit_staged_modules_for_publication(vec![token, duplicate]),
            Err(GenerationCommitError::DuplicateModule { module })
                if module == info.name
        ));
        assert_eq!(server.next_native_generation, 1);
        assert!(server.pending_module(&info.name).is_none());
        assert!(server.lookup_current(&info.name).is_none());
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Current,),
            None,
        );
    }

    #[test]
    fn stale_batch_member_fails_before_any_interpreter_commit() {
        let (mut server, _owner) = native_code_server();
        let (first, first_info) = make_module("preflight_batch_first");
        let (second, second_info) = make_module("preflight_batch_second");
        let first_token = server
            .stage_module(first, first_info.clone(), None)
            .expect("first candidate stages");
        let stale_second = server
            .stage_module(second, second_info.clone(), None)
            .expect("second candidate stages");
        let stale_copy = StagedModuleToken {
            module: stale_second.module.clone(),
            code_server_id: stale_second.code_server_id,
            generation: stale_second.generation,
        };
        server
            .abort_staged_module(stale_second)
            .expect("second candidate aborts");
        let (replacement, replacement_info) = make_module("preflight_batch_second");
        let _replacement_token = server
            .stage_module(replacement, replacement_info, None)
            .expect("replacement occupies the pending slot");

        assert!(matches!(
            server.commit_staged_modules_for_publication(vec![
                first_token,
                stale_copy,
            ]),
            Err(GenerationCommitError::Pending(
                PendingModuleError::StaleCandidate { module }
            )) if module == second_info.name
        ));
        assert_eq!(server.next_native_generation, 1);
        assert!(server.pending_module(&first_info.name).is_none());
        assert!(server.pending_module(&second_info.name).is_some());
        assert!(server.lookup_current(&first_info.name).is_none());
        assert!(server.lookup_current(&second_info.name).is_none());
    }

    #[test]
    fn resource_collision_rolls_back_rows_and_terminalizes_the_exact_batch() {
        const FIRST: &str = "seal_resource_first";
        const CONFLICT: &str = "seal_resource_conflict";

        let (mut server, _owner) = native_code_server();
        let (existing_module, existing_info) = make_module(CONFLICT);
        assert_eq!(
            server.load_module(Arc::clone(&existing_module), existing_info.clone()),
            LoadResult::Loaded,
        );
        let existing_resources =
            bound_resource_set::<ExistingBatchResource>(&server, CONFLICT, "shared");
        existing_resources
            .open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
            .expect("existing current generation publishes its test resource");
        let existing_entry = server
            .modules
            .get_mut(&existing_info.name)
            .expect("existing generation remains registered");
        existing_entry.nif = Some(ModuleNifBinding::Loaded {
            resources: Arc::clone(&existing_resources),
            searchable: true,
        });

        let (first_module, first_info) = make_module(FIRST);
        let first_token = server
            .stage_module(first_module, first_info.clone(), None)
            .expect("first batch candidate stages");
        let first_resources = bound_resource_set::<FirstBatchResource>(&server, FIRST, "first");
        let first_pending = server
            .modules
            .get_mut(&first_info.name)
            .and_then(|entry| entry.pending.as_mut())
            .expect("first batch candidate remains pending");
        first_pending.nif = Some(ModuleNifBinding::Loaded {
            resources: Arc::clone(&first_resources),
            searchable: false,
        });

        let (conflicting_module, conflicting_info) = make_module(CONFLICT);
        let conflicting_token = server
            .stage_module(conflicting_module, conflicting_info.clone(), None)
            .expect("conflicting replacement stages");
        let conflicting_resources =
            bound_resource_set::<ConflictingBatchResource>(&server, CONFLICT, "shared");
        let conflicting_pending = server
            .modules
            .get_mut(&conflicting_info.name)
            .and_then(|entry| entry.pending.as_mut())
            .expect("conflicting batch candidate remains pending");
        conflicting_pending.nif = Some(ModuleNifBinding::Loaded {
            resources: Arc::clone(&conflicting_resources),
            searchable: false,
        });

        assert!(matches!(
            server.commit_staged_modules_for_publication(vec![
                first_token,
                conflicting_token,
            ]),
            Err(GenerationCommitError::Pending(
                PendingModuleError::ResourceType {
                    module,
                    source: dreamvm_resources::NativeResourceOpenError::AlreadyExists {
                        module: CONFLICT,
                        name: "shared",
                    },
                }
            )) if module == conflicting_info.name
        ));

        assert_eq!(
            server.next_native_generation, 3,
            "abandoned identities are released but never reused",
        );
        assert!(server.pending_module(&first_info.name).is_none());
        assert!(server.pending_module(&conflicting_info.name).is_none());
        assert!(server.lookup_current(&first_info.name).is_none());
        assert!(
            server
                .lookup_current(&existing_info.name)
                .is_some_and(|current| Arc::ptr_eq(&current, &existing_module))
        );
        assert!(!first_resources.is_resource_type_searchable("first"));
        assert!(!conflicting_resources.is_resource_type_searchable("shared"));
        assert!(existing_resources.is_resource_type_searchable("shared"));
        assert_eq!(
            server.committed_generation_snapshot(&existing_info.name, ModuleGeneration::Current,),
            None,
            "resource rollback cannot mint a seal for raw current code",
        );
    }

    #[test]
    fn shared_batch_finish_is_all_or_none_when_one_generation_turns_stale() {
        let (mut server, _owner) = native_code_server();
        let (first, first_info) = make_module("batch_first");
        let (second, second_info) = make_module("batch_second");
        let first_token = server
            .stage_module(first, first_info.clone(), None)
            .expect("first candidate stages");
        let second_token = server
            .stage_module(second, second_info.clone(), None)
            .expect("second candidate stages");
        let (_, receipt) = server
            .commit_staged_modules_for_publication(vec![first_token, second_token])
            .expect("batch commits under one code-server owner");

        let (replacement, replacement_info) = make_module("batch_second");
        assert_eq!(
            server.load_module(replacement, replacement_info),
            LoadResult::Upgraded
        );
        assert_eq!(
            server.finish_generation_publication(receipt),
            Err(GenerationSealError::StaleGeneration {
                module: second_info.name.clone(),
            })
        );
        assert_eq!(
            server.committed_generation_snapshot(&first_info.name, ModuleGeneration::Current,),
            None,
            "the valid batch member is not partially sealed"
        );
        assert_eq!(
            server.committed_generation_snapshot(&second_info.name, ModuleGeneration::Old,),
            None
        );
    }

    #[test]
    fn identical_reload_keeps_distinct_current_and_old_generation_records() {
        let (mut server, _owner) = native_code_server();
        let (first, first_info) = make_module_with_md5("identical_reload", 7);
        publish_staged_generation(&mut server, first, first_info.clone());
        let first_record = Arc::clone(
            &server
                .entry(&first_info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .expect("first seal exists")
                .record,
        );

        let (second, second_info) = make_module_with_md5("identical_reload", 7);
        publish_staged_generation(&mut server, second, second_info.clone());
        let entry = server.entry(&second_info.name).expect("reload is retained");
        let current = &entry
            .native_generation
            .as_ref()
            .expect("second seal exists")
            .record;
        let old = &entry
            .native_generation_old
            .as_ref()
            .expect("first seal moved to old")
            .record;
        assert!(!Arc::ptr_eq(current, old));
        assert!(Arc::ptr_eq(old, &first_record));
        assert_ne!(current._generation, old._generation);
        assert_eq!(
            current.snapshot().state,
            Some(CommittedGenerationLifecycle::Current)
        );
        assert_eq!(
            old.snapshot().state,
            Some(CommittedGenerationLifecycle::Old)
        );
    }

    #[test]
    fn delete_rollback_and_purge_drive_distinct_terminal_lifecycles() {
        let (mut server, _owner) = native_code_server();
        let (first, first_info) = make_module("seal_lifecycle");
        publish_staged_generation(&mut server, first, first_info.clone());
        let first_record = Arc::clone(
            &server
                .entry(&first_info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .expect("first seal exists")
                .record,
        );
        assert_eq!(
            server.delete_current(&first_info.name),
            DeleteResult::Deleted
        );
        assert_eq!(
            first_record.snapshot().state,
            Some(CommittedGenerationLifecycle::Old)
        );
        server.complete_old_callable_purge_for_test(&first_info.name);
        assert_eq!(
            first_record.snapshot().state,
            Some(CommittedGenerationLifecycle::Retired)
        );
        assert_eq!(first_record.snapshot().revision, 4);

        let (old, info) = make_module("seal_rollback");
        publish_staged_generation(&mut server, old, info.clone());
        let old_record = Arc::clone(
            &server
                .entry(&info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .expect("old candidate starts current")
                .record,
        );
        let (new, new_info) = make_module("seal_rollback");
        publish_staged_generation(&mut server, new, new_info);
        let replaced_record = Arc::clone(
            &server
                .entry(&info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .expect("replacement seal exists")
                .record,
        );
        assert_eq!(
            server.rollback_to_old(&info.name),
            RollbackResult::RolledBack
        );
        assert_eq!(
            replaced_record.snapshot().state,
            Some(CommittedGenerationLifecycle::Retired)
        );
        assert_eq!(
            old_record.snapshot().state,
            Some(CommittedGenerationLifecycle::Current)
        );
    }

    #[test]
    fn lifecycle_revision_exhaustion_retires_instead_of_wrapping() {
        let (mut server, _owner) = native_code_server();
        let (module, info) = make_module("route_exhaustion");
        publish_staged_generation(&mut server, module, info.clone());
        let record = Arc::clone(
            &server
                .entry(&info.name)
                .and_then(|entry| entry.native_generation.as_ref())
                .expect("seal exists")
                .record,
        );
        {
            let mut lifecycle = record
                .lifecycle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lifecycle.revision = u64::MAX;
        }
        assert_eq!(server.delete_current(&info.name), DeleteResult::Deleted);
        assert_eq!(
            record.snapshot(),
            CommittedGenerationSnapshot {
                state: Some(CommittedGenerationLifecycle::Retired),
                revision: u64::MAX,
                revision_exhausted: true,
            }
        );
        assert_eq!(
            server.committed_generation_snapshot(&info.name, ModuleGeneration::Old),
            None,
            "an exhausted route retains no callable seal"
        );
    }

    #[test]
    fn ensure_loaded_distinguishes_absence_source_failure_and_bad_beam() {
        let module = make_atom("typed_load");
        let atoms = AtomTable::default();
        let bifs = BifTable::new();

        let empty = tempfile::tempdir().unwrap();
        let mut server = CodeServer::new();
        assert_eq!(
            server.ensure_loaded(
                &module,
                &CodePath::from_dirs([empty.path().to_path_buf()]),
                &TableLowerer(&atoms),
                &bifs,
            ),
            Err(CodeServerError::NoFile("typed_load".to_string()))
        );

        let malformed_ez = empty.path().join("broken.ez");
        std::fs::write(&malformed_ez, b"not a zip").unwrap();
        let error = server
            .ensure_loaded(
                &module,
                &CodePath::from_dirs([malformed_ez.clone()]),
                &TableLowerer(&atoms),
                &bifs,
            )
            .unwrap_err();
        assert!(matches!(
            error,
            CodeServerError::SourceRead {
                module: ref name,
                source: ModuleReadError {
                    source_kind: crate::ModuleSourceKind::EzArchive,
                    path: ref source_path,
                    kind: crate::ModuleReadErrorKind::InvalidArchive,
                    ..
                },
            } if name == "typed_load" && source_path == &malformed_ez
        ));

        let beam_dir = empty.path().join("beam");
        std::fs::create_dir(&beam_dir).unwrap();
        std::fs::write(beam_dir.join("typed_load.beam"), b"not a BEAM").unwrap();
        assert!(matches!(
            server.ensure_loaded(
                &module,
                &CodePath::from_dirs([beam_dir]),
                &TableLowerer(&atoms),
                &bifs,
            ),
            Err(CodeServerError::Parse { module, .. }) if module == "typed_load"
        ));
    }

    // -----------------------------------------------------------------------
    // Two-version model: basic load paths
    // -----------------------------------------------------------------------

    #[test]
    fn load_into_empty_server_gives_loaded() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("mymod");
        let result = cs.load_module(dm, repr);
        assert_eq!(result, LoadResult::Loaded);
    }

    #[test]
    fn second_load_promotes_curr_to_old() {
        let mut cs = CodeServer::new();
        let (dm1, repr1) = make_module("mymod");
        let (dm2, repr2) = make_module("mymod");
        cs.load_module(dm1, repr1);
        let result = cs.load_module(dm2, repr2);
        assert_eq!(result, LoadResult::Upgraded);
        let entry = cs.entry(&make_atom("mymod")).unwrap();
        assert!(entry.curr.is_some(), "curr must be set after upgrade");
        assert!(entry.old.is_some(), "old must be set after upgrade");
    }

    #[test]
    fn third_load_fails_with_not_purged() {
        let mut cs = CodeServer::new();
        for _ in 0..2 {
            let (dm, repr) = make_module("mymod");
            cs.load_module(dm, repr);
        }
        let (dm3, repr3) = make_module("mymod");
        let result = cs.load_module(dm3, repr3);
        assert_eq!(result, LoadResult::NotPurged);
    }

    #[test]
    fn staged_first_load_is_explicit_and_not_current_until_commit() {
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let path = LoadedFilename::Path(PathBuf::from("/candidate/m.beam"));
        let (module, info) = make_module_with_md5("m", 1);
        let module_ptr = Arc::clone(&module);
        let expected_info = info.clone();

        let token = cs
            .stage_module(module, info, Some(path.clone()))
            .expect("empty module slot accepts a candidate");

        assert!(cs.lookup_current(&name).is_none());
        assert!(!cs.is_loaded(&name));
        assert!(cs.source_path(&name).is_none());
        assert_eq!(
            cs.iter().filter(|(_, entry)| entry.curr.is_some()).count(),
            0,
            "all_loaded's current-entry enumeration excludes the candidate"
        );
        assert!(
            cs.module_snapshot().is_empty(),
            "a pending first load is not reported as loaded in a crashdump"
        );
        let pending = cs.pending_module(&name).expect("candidate is explicit");
        assert!(Arc::ptr_eq(pending.module(), &module_ptr));
        assert_eq!(pending.info(), &expected_info);
        assert_eq!(pending.source_path(), Some(&path));

        assert_eq!(cs.commit_staged_module(token), Ok(LoadResult::Loaded));
        assert!(cs.pending_module(&name).is_none());
        assert!(Arc::ptr_eq(
            &cs.lookup_current(&name).expect("candidate becomes current"),
            &module_ptr
        ));
        assert_eq!(cs.source_path(&name), Some(&path));
        assert_eq!(cs.module_snapshot().len(), 1);
    }

    #[test]
    fn preloaded_source_path_is_the_fallback_for_an_installed_generation() {
        let mut cs = CodeServer::new();
        let name = make_atom("preloaded_module");
        cs.register_preloaded(name.clone());
        assert!(cs.is_flagged_sticky(&name));
        assert!(cs.is_sticky(&name));

        let (module, info) = make_module("preloaded_module");
        assert_eq!(cs.load_module(module, info), LoadResult::Loaded);
        assert_eq!(
            cs.source_path(&name),
            Some(LoadedFilename::preloaded_ref()),
            "an installed wrapper generation does not hide the preloaded identity"
        );

        let (blocked, blocked_info) = make_module("preloaded_module");
        assert_eq!(
            cs.stage_module(blocked, blocked_info, None)
                .expect_err("a populated preloaded module rejects replacement"),
            StageModuleError::StickyDirectory {
                module: name.clone()
            }
        );

        let recorded = LoadedFilename::Atom("cover_compiled".to_owned());
        cs.set_loaded_filename(&name, recorded.clone());
        assert_eq!(
            cs.source_path(&name),
            Some(&recorded),
            "an explicit current-generation filename takes precedence"
        );
    }

    #[test]
    fn stage_rejects_a_loaded_sticky_module_without_mutation() {
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let (current, current_info) = make_module("m");
        let current_ptr = Arc::clone(&current);
        assert_eq!(cs.load_module(current, current_info), LoadResult::Loaded);
        cs.stick_module(name.clone());

        let (candidate, candidate_info) = make_module("m");
        assert_eq!(
            cs.stage_module(candidate, candidate_info, None)
                .expect_err("a loaded sticky module rejects a candidate"),
            StageModuleError::StickyDirectory {
                module: name.clone()
            }
        );
        assert!(Arc::ptr_eq(
            &cs.lookup_current(&name).expect("current remains installed"),
            &current_ptr
        ));
        assert!(cs.pending_module(&name).is_none());
        assert!(!cs.has_old_code(&name));
    }

    #[test]
    fn stage_allows_a_flagged_module_that_is_not_loaded() {
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        cs.stick_module(name.clone());
        assert!(!cs.is_sticky(&name));

        let (candidate, candidate_info) = make_module("m");
        let token = cs
            .stage_module(candidate, candidate_info, None)
            .expect("OTP allows the first load of an unloaded flagged module");
        assert_eq!(cs.commit_staged_module(token), Ok(LoadResult::Loaded));
        assert!(cs.is_sticky(&name));
    }

    #[test]
    fn ensure_loaded_can_activate_a_preloaded_wrapper_without_unsticking() {
        let module = make_atom("on_load_test");
        let atoms = AtomTable::default();
        let bifs = BifTable::new();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("on_load_test.beam"), ON_LOAD_TEST_BEAM).unwrap();
        let mut server = CodeServer::new();
        server.register_preloaded(module.clone());

        assert_eq!(
            server.ensure_loaded(
                &module,
                &CodePath::from_dirs([dir.path().to_path_buf()]),
                &TableLowerer(&atoms),
                &bifs,
            ),
            Ok(EnsureLoaded::Loaded)
        );
        assert!(server.lookup_current(&module).is_some());
        assert!(server.is_sticky(&module));
    }

    #[test]
    fn staged_upgrade_preserves_current_then_commits_complete_generations() {
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let old_path = LoadedFilename::Path(PathBuf::from("/old/m.beam"));
        let new_path = LoadedFilename::Atom("cover_compiled".to_owned());
        let (old_module, old_info) = make_module_with_md5("m", 1);
        let old_module_ptr = Arc::clone(&old_module);
        let expected_old_info = old_info.clone();
        cs.load_module(old_module, old_info);
        cs.set_loaded_filename(&name, old_path.clone());

        let (candidate, candidate_info) = make_module_with_md5("m", 2);
        let candidate_ptr = Arc::clone(&candidate);
        let expected_candidate_info = candidate_info.clone();
        let token = cs
            .stage_module(candidate, candidate_info, Some(new_path.clone()))
            .expect("free old and pending slots accept an upgrade candidate");

        assert!(Arc::ptr_eq(
            &cs.lookup_current(&name)
                .expect("old current stays callable"),
            &old_module_ptr
        ));
        assert!(!cs.has_old_code(&name));
        assert_eq!(cs.source_path(&name), Some(&old_path));

        assert_eq!(cs.commit_staged_module(token), Ok(LoadResult::Upgraded));
        let entry = cs.entry(&name).expect("committed entry remains registered");
        assert!(Arc::ptr_eq(entry.curr.as_ref().unwrap(), &candidate_ptr));
        assert_eq!(entry.info.as_ref(), Some(&expected_candidate_info));
        assert!(Arc::ptr_eq(entry.old.as_ref().unwrap(), &old_module_ptr));
        assert_eq!(entry.info_old.as_ref(), Some(&expected_old_info));
        assert_eq!(entry.source_path.as_ref(), Some(&new_path));
        assert_eq!(entry.source_path_old.as_ref(), Some(&old_path));
    }

    #[test]
    fn stage_rejections_do_not_mutate_current_or_existing_candidate() {
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let (current, current_repr) = make_module("m");
        let current_ptr = Arc::clone(&current);
        cs.load_module(current, current_repr);

        let (first, first_repr) = make_module("m");
        let first_ptr = Arc::clone(&first);
        let _token = cs
            .stage_module(first, first_repr, None)
            .expect("first candidate stages");
        let (second, second_repr) = make_module("m");
        assert_eq!(
            cs.stage_module(second, second_repr, None)
                .expect_err("a second pending candidate is rejected"),
            StageModuleError::PendingCandidate {
                module: name.clone()
            }
        );
        assert!(Arc::ptr_eq(
            &cs.lookup_current(&name).unwrap(),
            &current_ptr
        ));
        assert!(Arc::ptr_eq(
            cs.pending_module(&name).unwrap().module(),
            &first_ptr
        ));
        assert!(!cs.can_load(&name));

        let (immediate, immediate_repr) = make_module("m");
        assert_eq!(
            cs.load_module(immediate, immediate_repr),
            LoadResult::NotPurged,
            "the immediate compatibility path must not displace a candidate"
        );
        assert!(Arc::ptr_eq(
            cs.pending_module(&name).unwrap().module(),
            &first_ptr
        ));
    }

    #[test]
    fn final_candidate_generation_commits_once_then_exhausts_without_reuse() {
        let mut server = CodeServer::new();
        server.candidate_generation = CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (final_module, final_info) = make_module_with_md5("final_candidate_commit", 7);
        let final_ptr = Arc::clone(&final_module);
        let final_token = server
            .stage_module(final_module, final_info.clone(), None)
            .expect("the final candidate generation remains issuable");
        assert_eq!(final_token.generation, NonZeroU64::MAX);
        assert_eq!(
            server.candidate_generation,
            CandidateGenerationCursor::Exhausted,
            "issuing the final token latches exhaustion before publication",
        );
        assert_eq!(
            server.commit_staged_module(final_token),
            Ok(LoadResult::Loaded)
        );

        let (rejected, rejected_info) = make_module("after_final_candidate_commit");
        assert_eq!(
            server
                .stage_module(rejected, rejected_info.clone(), None)
                .expect_err("the candidate generation cannot wrap"),
            StageModuleError::GenerationExhausted {
                module: rejected_info.name.clone(),
            }
        );
        assert!(!server.is_registered(&rejected_info.name));
        assert!(Arc::ptr_eq(
            &server
                .lookup_current(&final_info.name)
                .expect("the final committed generation remains current"),
            &final_ptr,
        ));
        assert!(server.pending_module(&final_info.name).is_none());

        let (compatibility, compatibility_info) = make_module("compatibility_exhausted");
        assert_eq!(
            server.load_module(compatibility, compatibility_info.clone()),
            LoadResult::NotPurged,
            "the immediate compatibility path keeps its collapsed result surface",
        );
        assert!(!server.is_registered(&compatibility_info.name));
    }

    #[test]
    fn aborting_final_candidate_burns_id_and_preserves_all_existing_slots() {
        let mut server = CodeServer::new();
        let name = make_atom("stable_candidate_state");
        let old_path = LoadedFilename::Path(PathBuf::from("/old/stable.beam"));
        let current_path = LoadedFilename::Atom("cover_compiled".to_owned());
        let (old, old_info) = make_module_with_md5("stable_candidate_state", 1);
        let old_ptr = Arc::clone(&old);
        server.load_module(old, old_info.clone());
        server.set_loaded_filename(&name, old_path.clone());
        let (current, current_info) = make_module_with_md5("stable_candidate_state", 2);
        let current_ptr = Arc::clone(&current);
        server.load_module(current, current_info.clone());
        server.set_loaded_filename(&name, current_path.clone());

        server.candidate_generation = CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (aborted, aborted_info) = make_module("final_candidate_abort");
        let final_token = server
            .stage_module(aborted, aborted_info.clone(), None)
            .expect("the final candidate generation stages");
        let stale_final = StagedModuleToken {
            module: final_token.module.clone(),
            code_server_id: final_token.code_server_id,
            generation: final_token.generation,
        };

        let (blocked_pending, blocked_pending_info) = make_module("final_candidate_abort");
        assert_eq!(
            server
                .stage_module(blocked_pending, blocked_pending_info, None)
                .expect_err("pending state precedes clock exhaustion"),
            StageModuleError::PendingCandidate {
                module: aborted_info.name.clone(),
            }
        );
        let (rejected, rejected_info) = make_module("after_final_candidate_abort");
        assert_eq!(
            server
                .stage_module(rejected, rejected_info.clone(), None)
                .expect_err("a later batch member observes terminal exhaustion"),
            StageModuleError::GenerationExhausted {
                module: rejected_info.name.clone(),
            }
        );
        assert!(!server.is_registered(&rejected_info.name));
        server
            .abort_staged_module(final_token)
            .expect("batch rollback aborts the earlier final candidate");
        assert!(!server.is_registered(&aborted_info.name));
        assert_eq!(
            server.commit_staged_module(stale_final),
            Err(PendingModuleError::NoCandidate {
                module: aborted_info.name.clone(),
            }),
            "a retained test duplicate cannot resurrect the exhausted ID",
        );

        let entry = server
            .entry(&name)
            .expect("existing slots remain registered");
        assert!(Arc::ptr_eq(entry.curr.as_ref().unwrap(), &current_ptr));
        assert!(Arc::ptr_eq(entry.old.as_ref().unwrap(), &old_ptr));
        assert_eq!(entry.info.as_ref(), Some(&current_info));
        assert_eq!(entry.info_old.as_ref(), Some(&old_info));
        assert_eq!(entry.source_path.as_ref(), Some(&current_path));
        assert_eq!(entry.source_path_old.as_ref(), Some(&old_path));
        assert!(entry.pending.is_none());
        assert!(entry.nif.is_none());
        assert!(entry.nif_old.is_none());
        assert!(entry.native_generation.is_none());
        assert!(entry.native_generation_old.is_none());
        assert!(entry.native_generation_record.is_none());
        assert!(entry.native_generation_record_old.is_none());

        let (not_purged, not_purged_info) = make_module("stable_candidate_state");
        assert_eq!(
            server
                .stage_module(not_purged, not_purged_info, None)
                .expect_err("occupied callable slots precede exhaustion"),
            StageModuleError::NotPurged {
                module: name.clone(),
            }
        );
        server.stick_module(name.clone());
        let (sticky, sticky_info) = make_module("stable_candidate_state");
        assert_eq!(
            server
                .stage_module(sticky, sticky_info, None)
                .expect_err("sticky state precedes exhaustion"),
            StageModuleError::StickyDirectory { module: name }
        );
    }

    #[test]
    fn exhausted_stage_preserves_deleted_old_generation_exactly() {
        let mut server = CodeServer::new();
        let name = make_atom("exhausted_deleted_old");
        let path = LoadedFilename::Path(PathBuf::from("/old/deleted.beam"));
        let (old, old_info) = make_module_with_md5("exhausted_deleted_old", 3);
        let old_ptr = Arc::clone(&old);
        server.load_module(old, old_info.clone());
        server.set_loaded_filename(&name, path.clone());
        assert_eq!(server.delete_current(&name), DeleteResult::Deleted);
        server.candidate_generation = CandidateGenerationCursor::Exhausted;

        let (candidate, candidate_info) = make_module("exhausted_deleted_old");
        assert_eq!(
            server
                .stage_module(candidate, candidate_info, None)
                .expect_err("old-only shape is admissible until clock exhaustion"),
            StageModuleError::GenerationExhausted {
                module: name.clone(),
            }
        );
        let entry = server.entry(&name).expect("old-only entry remains exact");
        assert!(entry.curr.is_none());
        assert!(Arc::ptr_eq(entry.old.as_ref().unwrap(), &old_ptr));
        assert_eq!(entry.info_old.as_ref(), Some(&old_info));
        assert_eq!(entry.source_path_old.as_ref(), Some(&path));
        assert!(entry.pending.is_none());
        assert!(entry.nif.is_none());
        assert!(entry.nif_old.is_none());
        assert!(entry.native_generation.is_none());
        assert!(entry.native_generation_old.is_none());
        assert!(entry.native_generation_record.is_none());
        assert!(entry.native_generation_record_old.is_none());
    }

    #[test]
    fn semantic_stage_rejections_do_not_burn_the_final_generation() {
        let mut sticky_server = CodeServer::new();
        let sticky_name = make_atom("final_generation_sticky");
        let (sticky_current, sticky_current_info) = make_module("final_generation_sticky");
        let sticky_current_ptr = Arc::clone(&sticky_current);
        sticky_server.load_module(sticky_current, sticky_current_info);
        sticky_server.stick_module(sticky_name.clone());
        sticky_server.candidate_generation =
            CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (sticky_candidate, sticky_info) = make_module("final_generation_sticky");
        assert_eq!(
            sticky_server
                .stage_module(sticky_candidate, sticky_info, None)
                .expect_err("sticky rejection precedes generation issue"),
            StageModuleError::StickyDirectory {
                module: sticky_name.clone(),
            }
        );
        assert_eq!(
            sticky_server.candidate_generation,
            CandidateGenerationCursor::Next(NonZeroU64::MAX),
        );
        assert!(Arc::ptr_eq(
            &sticky_server.lookup_current(&sticky_name).unwrap(),
            &sticky_current_ptr,
        ));
        sticky_server.unstick_module(&sticky_name);
        let (sticky_retry, sticky_retry_info) = make_module("final_generation_sticky");
        let sticky_token = sticky_server
            .stage_module(sticky_retry, sticky_retry_info, None)
            .expect("the sticky rejection did not burn the final ID");
        assert_eq!(sticky_token.generation, NonZeroU64::MAX);
        sticky_server.abort_staged_module(sticky_token).unwrap();

        let mut pending_server = CodeServer::new();
        let pending_name = make_atom("final_generation_pending");
        let (pending_current, pending_current_info) = make_module("final_generation_pending");
        let pending_current_ptr = Arc::clone(&pending_current);
        pending_server.load_module(pending_current, pending_current_info);
        let (pending, pending_info) = make_module_with_md5("final_generation_pending", 1);
        let pending_ptr = Arc::clone(&pending);
        let pending_token = pending_server
            .stage_module(pending, pending_info, None)
            .expect("setup candidate stages");
        pending_server.candidate_generation =
            CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (pending_blocked, pending_blocked_info) = make_module("final_generation_pending");
        assert_eq!(
            pending_server
                .stage_module(pending_blocked, pending_blocked_info, None)
                .expect_err("pending rejection precedes generation issue"),
            StageModuleError::PendingCandidate {
                module: pending_name.clone(),
            }
        );
        assert_eq!(
            pending_server.candidate_generation,
            CandidateGenerationCursor::Next(NonZeroU64::MAX),
        );
        assert!(Arc::ptr_eq(
            &pending_server.lookup_current(&pending_name).unwrap(),
            &pending_current_ptr,
        ));
        assert!(Arc::ptr_eq(
            pending_server
                .pending_module(&pending_name)
                .unwrap()
                .module(),
            &pending_ptr,
        ));
        pending_server.abort_staged_module(pending_token).unwrap();
        let (pending_retry, pending_retry_info) = make_module("final_generation_pending");
        let pending_retry_token = pending_server
            .stage_module(pending_retry, pending_retry_info, None)
            .expect("the pending rejection did not burn the final ID");
        assert_eq!(pending_retry_token.generation, NonZeroU64::MAX);
        pending_server
            .abort_staged_module(pending_retry_token)
            .unwrap();

        let mut occupied_server = CodeServer::new();
        let occupied_name = make_atom("final_generation_not_purged");
        let (occupied_old, occupied_old_info) = make_module("final_generation_not_purged");
        let occupied_old_ptr = Arc::clone(&occupied_old);
        occupied_server.load_module(occupied_old, occupied_old_info);
        let (occupied_current, occupied_current_info) =
            make_module_with_md5("final_generation_not_purged", 2);
        let occupied_current_ptr = Arc::clone(&occupied_current);
        occupied_server.load_module(occupied_current, occupied_current_info);
        occupied_server.candidate_generation =
            CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (occupied_candidate, occupied_info) = make_module("final_generation_not_purged");
        assert_eq!(
            occupied_server
                .stage_module(occupied_candidate, occupied_info, None)
                .expect_err("occupied slots precede generation issue"),
            StageModuleError::NotPurged {
                module: occupied_name.clone(),
            }
        );
        assert_eq!(
            occupied_server.candidate_generation,
            CandidateGenerationCursor::Next(NonZeroU64::MAX),
        );
        let occupied_entry = occupied_server.entry(&occupied_name).unwrap();
        assert!(Arc::ptr_eq(
            occupied_entry.curr.as_ref().unwrap(),
            &occupied_current_ptr,
        ));
        assert!(Arc::ptr_eq(
            occupied_entry.old.as_ref().unwrap(),
            &occupied_old_ptr,
        ));
        occupied_server.complete_old_callable_purge_for_test(&occupied_name);
        let (occupied_retry, occupied_retry_info) = make_module("final_generation_not_purged");
        let occupied_token = occupied_server
            .stage_module(occupied_retry, occupied_retry_info, None)
            .expect("the occupied-slot rejection did not burn the final ID");
        assert_eq!(occupied_token.generation, NonZeroU64::MAX);
        occupied_server.abort_staged_module(occupied_token).unwrap();
    }

    #[test]
    fn atomic_stage_exhaustion_aborts_every_issued_prefix() {
        let mut first_server = CodeServer::new();
        first_server.candidate_generation = CandidateGenerationCursor::Exhausted;
        let (first, first_info) = make_module("atomic_exhausted_first");
        let first_owner = Arc::downgrade(&first);
        let (second, second_info) = make_module("atomic_exhausted_later");
        let second_owner = Arc::downgrade(&second);
        assert_eq!(
            first_server
                .stage_modules_atomically(vec![
                    (first, first_info.clone(), None),
                    (second, second_info.clone(), None),
                ])
                .expect_err("first batch member observes terminal exhaustion"),
            StageModuleError::GenerationExhausted {
                module: first_info.name.clone(),
            }
        );
        assert!(!first_server.is_registered(&first_info.name));
        assert!(!first_server.is_registered(&second_info.name));
        assert!(first_owner.upgrade().is_none());
        assert!(second_owner.upgrade().is_none());

        let mut prefix_server = CodeServer::new();
        let (unrelated, unrelated_info) = make_module("atomic_unrelated_pending");
        let unrelated_owner = Arc::clone(&unrelated);
        let unrelated_token = prefix_server
            .stage_module(unrelated, unrelated_info.clone(), None)
            .expect("unrelated candidate stages before the batch");
        prefix_server.candidate_generation =
            CandidateGenerationCursor::starting_at(NonZeroU64::MAX);
        let (prefix, prefix_info) = make_module("atomic_exhausted_prefix");
        let prefix_owner = Arc::downgrade(&prefix);
        let (failing, failing_info) = make_module("atomic_exhausted_second");
        let failing_owner = Arc::downgrade(&failing);
        assert_eq!(
            prefix_server
                .stage_modules_atomically(vec![
                    (prefix, prefix_info.clone(), None),
                    (failing, failing_info.clone(), None),
                ])
                .expect_err("second batch member observes terminal exhaustion"),
            StageModuleError::GenerationExhausted {
                module: failing_info.name.clone(),
            }
        );
        assert_eq!(
            prefix_server.candidate_generation,
            CandidateGenerationCursor::Exhausted,
        );
        assert!(!prefix_server.is_registered(&prefix_info.name));
        assert!(!prefix_server.is_registered(&failing_info.name));
        assert!(Arc::ptr_eq(
            prefix_server
                .pending_module(&unrelated_info.name)
                .expect("batch rollback preserves unrelated pending state")
                .module(),
            &unrelated_owner,
        ));
        assert!(prefix_owner.upgrade().is_none());
        assert!(failing_owner.upgrade().is_none());
        prefix_server
            .abort_staged_module(unrelated_token)
            .expect("unrelated candidate retains its exact token");
    }

    #[test]
    fn two_occupied_callable_slots_reject_staging_without_mutating_current() {
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let (v1, repr1) = make_module("m");
        cs.load_module(v1, repr1);
        let (v2, repr2) = make_module("m");
        let v2_ptr = Arc::clone(&v2);
        cs.load_module(v2, repr2);

        let (v3, repr3) = make_module("m");
        assert_eq!(
            cs.stage_module(v3, repr3, None)
                .expect_err("two occupied callable generations reject staging"),
            StageModuleError::NotPurged {
                module: name.clone()
            }
        );
        assert!(Arc::ptr_eq(&cs.lookup_current(&name).unwrap(), &v2_ptr));
        assert!(cs.pending_module(&name).is_none());
    }

    #[test]
    fn deleted_old_generation_leaves_current_slot_available_for_reload() {
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let old_path = LoadedFilename::Path(PathBuf::from("/old/m.beam"));
        let new_path = LoadedFilename::Path(PathBuf::from("/new/m.beam"));
        let (old, old_info) = make_module_with_md5("m", 1);
        let old_ptr = Arc::clone(&old);
        let expected_old_info = old_info.clone();
        cs.load_module(old, old_info);
        cs.set_loaded_filename(&name, old_path.clone());

        // Registry shape after code:delete/1: the complete current
        // generation becomes old and the current slot is empty.
        assert_eq!(cs.delete_current(&name), DeleteResult::Deleted);
        assert!(
            cs.can_load(&name),
            "delete leaves room for replacement code"
        );

        let (replacement, replacement_repr) = make_module("m");
        let replacement_ptr = Arc::clone(&replacement);
        let token = cs
            .stage_module(replacement, replacement_repr, Some(new_path.clone()))
            .expect("an empty current slot accepts a replacement candidate");
        assert!(cs.lookup_current(&name).is_none());
        assert_eq!(cs.commit_staged_module(token), Ok(LoadResult::Loaded));

        let entry = cs.entry(&name).expect("reload keeps the module registered");
        assert!(Arc::ptr_eq(entry.curr.as_ref().unwrap(), &replacement_ptr));
        assert!(Arc::ptr_eq(entry.old.as_ref().unwrap(), &old_ptr));
        assert_eq!(entry.info_old.as_ref(), Some(&expected_old_info));
        assert_eq!(entry.source_path.as_ref(), Some(&new_path));
        assert_eq!(entry.source_path_old.as_ref(), Some(&old_path));
    }

    #[test]
    fn abort_preserves_current_and_removes_an_empty_first_load_entry() {
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let (candidate, candidate_repr) = make_module("m");
        let token = cs
            .stage_module(candidate, candidate_repr, None)
            .expect("first-load candidate stages");
        cs.abort_staged_module(token)
            .expect("first-load candidate aborts");
        assert!(!cs.is_registered(&name));
        assert!(cs.lookup_current(&name).is_none());

        let (current, current_repr) = make_module("m");
        let current_ptr = Arc::clone(&current);
        cs.load_module(current, current_repr);
        let (replacement, replacement_repr) = make_module("m");
        let token = cs
            .stage_module(replacement, replacement_repr, None)
            .expect("upgrade candidate stages");
        cs.abort_staged_module(token)
            .expect("upgrade candidate aborts");
        assert!(Arc::ptr_eq(
            &cs.lookup_current(&name).unwrap(),
            &current_ptr
        ));
        assert!(!cs.has_old_code(&name));
        assert!(cs.pending_module(&name).is_none());
    }

    #[test]
    fn stale_candidate_token_cannot_finalize_a_replacement() {
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let (candidate_a, repr_a) = make_module("m");
        let token_a = cs
            .stage_module(candidate_a, repr_a, None)
            .expect("candidate A stages");
        // Tests inside the registry can model a delayed duplicate capability;
        // public callers cannot clone or construct this opaque token.
        let late_a = StagedModuleToken {
            module: token_a.module.clone(),
            code_server_id: token_a.code_server_id,
            generation: token_a.generation,
        };
        cs.abort_staged_module(token_a)
            .expect("coordinator aborts candidate A");

        let (candidate_b, repr_b) = make_module("m");
        let candidate_b_ptr = Arc::clone(&candidate_b);
        let token_b = cs
            .stage_module(candidate_b, repr_b, None)
            .expect("candidate B stages after A aborts");
        assert_eq!(
            cs.commit_staged_module(late_a),
            Err(PendingModuleError::StaleCandidate {
                module: name.clone()
            })
        );
        assert!(cs.lookup_current(&name).is_none());
        assert!(Arc::ptr_eq(
            cs.pending_module(&name).unwrap().module(),
            &candidate_b_ptr
        ));
        assert_eq!(cs.commit_staged_module(token_b), Ok(LoadResult::Loaded));
    }

    // -----------------------------------------------------------------------
    // Sticky-module tracking (code:is_sticky/1, stick_dir/1, unstick_dir/1)
    // -----------------------------------------------------------------------

    #[test]
    fn is_sticky_is_false_for_unloaded_module_even_when_flagged() {
        // OTP: `is_sticky/2` is `module_loaded(M) andalso flag_set`. A module
        // flagged sticky but NOT loaded is `false` -- the flag alone is not
        // enough.
        let mut cs = CodeServer::new();
        cs.stick_module(make_atom("ghost"));
        assert!(
            !cs.is_sticky(&make_atom("ghost")),
            "a flagged-but-unloaded module must not be sticky"
        );
    }

    #[test]
    fn is_sticky_is_false_for_loaded_unflagged_module() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("mymod");
        cs.load_module(dm, repr);
        assert!(
            !cs.is_sticky(&make_atom("mymod")),
            "a loaded module without the sticky flag must not be sticky"
        );
    }

    #[test]
    fn is_sticky_is_true_only_when_loaded_and_flagged() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("mymod");
        cs.load_module(dm, repr);
        cs.stick_module(make_atom("mymod"));
        assert!(
            cs.is_sticky(&make_atom("mymod")),
            "a loaded + flagged module must be sticky"
        );
        cs.unstick_module(&make_atom("mymod"));
        assert!(
            !cs.is_sticky(&make_atom("mymod")),
            "unstick clears the flag"
        );
    }

    // -----------------------------------------------------------------------
    // can_load: the prepare-time purge-state probe
    // -----------------------------------------------------------------------

    #[test]
    fn can_load_is_true_for_unregistered_module() {
        let cs = CodeServer::new();
        assert!(cs.can_load(&make_atom("ghost")));
    }

    #[test]
    fn can_load_is_true_when_only_curr_present() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr);
        assert!(cs.can_load(&make_atom("m")), "free old slot can load");
    }

    #[test]
    fn can_load_is_true_when_only_deleted_old_present() {
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr);
        assert_eq!(cs.delete_current(&name), DeleteResult::Deleted);
        assert!(cs.can_load(&name), "empty current slot can be reloaded");
    }

    #[test]
    fn can_load_is_false_when_both_slots_occupied() {
        let mut cs = CodeServer::new();
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        assert!(
            !cs.can_load(&make_atom("m")),
            "two occupied callable slots would return NotPurged; can_load must say no"
        );
        // And it agrees with what a real load would actually return.
        let (dm3, repr3) = make_module("m");
        assert_eq!(cs.load_module(dm3, repr3), LoadResult::NotPurged);
    }

    // -----------------------------------------------------------------------
    // rollback_to_old: the registry leg of cluster rollback
    // -----------------------------------------------------------------------

    #[test]
    fn rollback_re_promotes_old_to_curr() {
        let mut cs = CodeServer::new();
        let (dm1, repr1) = make_module("m");
        let dm1_ptr = Arc::clone(&dm1);
        cs.load_module(dm1, repr1);
        let (dm2, repr2) = make_module("m");
        assert_eq!(cs.load_module(dm2, repr2), LoadResult::Upgraded);

        // Roll back: v1 (old) must become curr again, v2 discarded.
        assert_eq!(
            cs.rollback_to_old(&make_atom("m")),
            RollbackResult::RolledBack
        );
        let entry = cs.entry(&make_atom("m")).unwrap();
        assert!(
            Arc::ptr_eq(entry.curr.as_ref().unwrap(), &dm1_ptr),
            "curr must be v1 again after rollback"
        );
        assert!(entry.old.is_none(), "old slot empty after re-promotion");
    }

    #[test]
    fn rollback_restores_old_generations_source_path() {
        // v1 loaded from /old/m.beam, upgraded to v2 from /new/m.beam.
        // After a rollback to v1, is_loaded must report /old/m.beam, not /new.
        let mut cs = CodeServer::new();
        let m = make_atom("m");
        let old_path = PathBuf::from("/old/m.beam");
        let new_path = PathBuf::from("/new/m.beam");

        let (dm1, repr1) = make_module("m");
        cs.load_module(dm1, repr1);
        cs.set_source_path(&m, old_path.clone());

        let (dm2, repr2) = make_module("m");
        assert_eq!(cs.load_module(dm2, repr2), LoadResult::Upgraded);
        cs.set_source_path(&m, new_path.clone());
        assert_eq!(
            cs.source_path(&m),
            Some(&LoadedFilename::Path(new_path)),
            "v2 path before rollback"
        );

        assert_eq!(cs.rollback_to_old(&m), RollbackResult::RolledBack);
        assert_eq!(
            cs.source_path(&m),
            Some(&LoadedFilename::Path(old_path)),
            "after rollback, is_loaded must report v1's recorded path, not v2's"
        );
    }

    #[test]
    fn set_loaded_filename_preserves_atom_verbatim() {
        // A `code:load_binary/3` with an atom filename (the `cover` tool's
        // `cover_compiled`) must round-trip as an atom, not a path.
        let mut cs = CodeServer::new();
        let m = make_atom("m");
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr);
        cs.set_loaded_filename(&m, LoadedFilename::Atom("cover_compiled".to_owned()));
        assert_eq!(
            cs.source_path(&m),
            Some(&LoadedFilename::Atom("cover_compiled".to_owned())),
            "an atom filename must be recorded and returned verbatim"
        );
    }

    #[test]
    fn rollback_with_no_old_reports_no_prior_generation() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("m");
        cs.load_module(dm, repr); // fresh load, no old
        assert_eq!(
            cs.rollback_to_old(&make_atom("m")),
            RollbackResult::NoPriorGeneration,
            "a fresh load has nothing to roll back to"
        );
        // curr is left intact (we do not blow away the only version).
        assert!(cs.is_loaded(&make_atom("m")));
    }

    #[test]
    fn rollback_of_unregistered_module_reports_no_prior_generation() {
        let mut cs = CodeServer::new();
        assert_eq!(
            cs.rollback_to_old(&make_atom("ghost")),
            RollbackResult::NoPriorGeneration
        );
    }

    #[test]
    fn lookup_current_returns_none_for_unknown_module() {
        let cs = CodeServer::new();
        assert!(cs.lookup_current(&make_atom("ghost")).is_none());
    }

    #[test]
    fn lookup_current_returns_module_after_load() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("mymod");
        cs.load_module(dm, repr);
        assert!(cs.lookup_current(&make_atom("mymod")).is_some());
    }

    #[test]
    fn is_loaded_is_false_before_load() {
        let cs = CodeServer::new();
        assert!(!cs.is_loaded(&make_atom("x")));
    }

    #[test]
    fn is_loaded_is_true_after_load() {
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("x");
        cs.load_module(dm, repr);
        assert!(cs.is_loaded(&make_atom("x")));
    }

    #[test]
    fn len_tracks_distinct_modules() {
        let mut cs = CodeServer::new();
        assert_eq!(cs.len(), 0);
        let (dm, repr) = make_module("a");
        cs.load_module(dm, repr);
        assert_eq!(cs.len(), 1);
        let (dm2, repr2) = make_module("b");
        cs.load_module(dm2, repr2);
        assert_eq!(cs.len(), 2);
    }

    // -----------------------------------------------------------------------
    // Soft purge
    // -----------------------------------------------------------------------

    // The DECISION (which processes hold a live frame in the old instance) is
    // made by the interpreter-layer orchestrator over a real frame scan and
    // proven end-to-end by the `purge_live_frame` differential oracle. These
    // unit tests cover the registry's typed prepare/complete terminal and the
    // already-decided hard-purge signal set.

    #[test]
    fn complete_old_purge_on_absent_module_is_a_noop() {
        let mut cs = CodeServer::new();
        // No panic, no entry created.
        cs.complete_old_callable_purge_for_test(&make_atom("ghost"));
        assert!(cs.entry(&make_atom("ghost")).is_none());
    }

    #[test]
    fn complete_old_purge_clears_the_old_generation() {
        let mut cs = CodeServer::new();
        // Load twice to create curr + old.
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        assert!(cs.entry(&make_atom("m")).unwrap().old.is_some());
        cs.complete_old_callable_purge_for_test(&make_atom("m"));
        let entry = cs.entry(&make_atom("m")).unwrap();
        assert!(entry.old.is_none(), "old must be cleared after completion");
        assert!(entry.curr.is_some(), "curr must be untouched by completion");
    }

    #[test]
    fn complete_old_purge_prunes_a_deleted_module_entry() {
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let (module, info) = make_module("m");
        assert_eq!(cs.load_module(module, info), LoadResult::Loaded);
        assert_eq!(cs.delete_current(&name), DeleteResult::Deleted);
        assert!(cs.is_registered(&name));

        cs.complete_old_callable_purge_for_test(&name);

        assert!(!cs.is_registered(&name));
        assert!(cs.entry(&name).is_none());
        assert_eq!(cs.len(), 0);
        assert_eq!(cs.iter().count(), 0);
    }

    #[test]
    fn kill_pids_in_old_signals_only_the_named_set() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);
        let victim = pt.spawn(SpawnOpts::default());
        let bystander = pt.spawn(SpawnOpts::default());

        // The orchestrator decided `victim` holds a live old frame; `bystander`
        // does not. Only `victim` is in the set.
        kill_pids_in_old(&mut pt, std::slice::from_ref(&victim));

        assert!(
            pt.get(&victim)
                .expect("victim in table")
                .has_pending_signals(),
            "the named victim must have a kill signal queued"
        );
        assert!(
            !pt.get(&bystander)
                .expect("bystander in table")
                .has_pending_signals(),
            "a bystander not in the decided set must be untouched"
        );
    }

    #[test]
    fn kill_pids_in_old_uses_exact_route_when_pure_home_is_stale() {
        use dreamvm_resources::cross_sched::{Channel, CrossSchedSignal};

        let atoms = Arc::new(AtomTable::default());
        let mut source = ProcessTable::new(Arc::clone(&atoms));
        let mut owner = ProcessTable::with_pid_directory_in_domain(
            source.pid_directory_handle(),
            atoms,
            source.identity_domain().clone(),
        );
        let victim = owner.spawn(SpawnOpts::default());
        let producer = owner
            .get(&victim)
            .expect("victim is resident on its owner")
            .inbox
            .producer();
        let pid_directory = source.pid_directory_handle();
        let inbox_directory = pid_directory.enable_inbox_routes();
        let generation = pid_directory
            .directory_generation(&victim)
            .expect("victim has one live directory generation");
        pid_directory
            .seed_initial_route(&victim, generation, 1, producer)
            .expect("victim receives one exact route");

        let (raw_zero_tx, raw_zero_rx) = Channel::<CrossSchedSignal>::new();
        let (raw_one_tx, raw_one_rx) = Channel::<CrossSchedSignal>::new();
        source.install_cross_sched_outbox(0, vec![raw_zero_tx, raw_one_tx], Box::new(|_| 0));
        let (exact_zero_tx, exact_zero_rx) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        let (exact_one_tx, exact_one_rx) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        source.install_routed_cross_sched_outbox(
            vec![exact_zero_tx, exact_one_tx],
            Box::new(|_| None),
        );
        source.install_inbox_directory(inbox_directory);

        kill_pids_in_old(&mut source, std::slice::from_ref(&victim));

        assert!(raw_zero_rx.drain().is_empty());
        assert!(raw_one_rx.drain().is_empty());
        assert!(exact_zero_rx.drain().is_empty());
        assert!(matches!(
            exact_one_rx.drain().as_slice(),
            [routed]
                if matches!(routed.signal(), CrossSchedSignal::Wake { target } if target == &victim)
        ));
        assert_eq!(
            owner
                .get(&victim)
                .expect("victim remains resident before owner drain")
                .inbox
                .signal_len(),
            0,
            "hard-purge exit remains staged until the exact owner ingests"
        );
        owner.ingest(&victim);
        assert!(
            owner
                .get(&victim)
                .expect("victim remains resident after ingest")
                .has_pending_signals(),
            "the exact producer receives the hard-purge exit"
        );
    }

    #[test]
    fn kill_pids_in_old_with_empty_set_is_a_noop() {
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);
        let p = pt.spawn(SpawnOpts::default());
        kill_pids_in_old(&mut pt, &[]);
        assert!(
            !pt.get(&p).expect("process in table").has_pending_signals(),
            "an empty holder set must signal nobody"
        );
    }

    // -----------------------------------------------------------------------
    // on_load detection (real OTP-compiled fixtures, ADR 0008)
    //
    // OTP strips the `on_load` key from the Attr chunk and encodes an `on_load`
    // instruction in the Code chunk (`beam_asm.erl:101-122`). Detection must
    // therefore read the Code chunk, not the attributes. These tests use real
    // `.beam` bytes produced by the pinned OTP `erlc` (29.0.5); a constructed
    // Attr term would never reproduce what `erlc` actually emits and would let
    // the Attr-scan bug pass undetected.
    // -----------------------------------------------------------------------

    /// `tests/fixtures/on_load_test.beam` -- `-on_load(init/0)`, compiled
    /// against the pinned OTP. The `on_load` instruction lives in `init/0`'s
    /// body; the Attr chunk carries only `vsn` (no `on_load` key).
    static ON_LOAD_TEST_BEAM: &[u8] = include_bytes!("../tests/fixtures/on_load_test.beam");

    /// `factorial.beam` -- a module with no `-on_load` directive, used as the
    /// negative case.
    fn factorial_repr() -> ModuleRepr {
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        dreamvm_loader::parse_beam(bytes).expect("factorial fixture parses")
    }

    #[test]
    fn on_load_detected_from_code_chunk_not_attr() {
        let repr = dreamvm_loader::parse_beam(ON_LOAD_TEST_BEAM).expect("on_load fixture parses");

        // The Attr chunk must NOT carry the on_load key (OTP deletes it);
        // detection has to come from the Code-chunk instruction.
        if let Some(attrs) = &repr.attributes {
            let has_on_load_attr = match attrs {
                erly_etf::Term::List { elements, .. } => elements.iter().any(|item| {
                    matches!(item, erly_etf::Term::Tuple(t)
                        if matches!(&t.first(), Some(erly_etf::Term::Atom(a)) if a.as_str() == "on_load"))
                }),
                _ => false,
            };
            assert!(
                !has_on_load_attr,
                "OTP strips on_load from Attr; fixture must not carry it"
            );
        }

        let fn_name = repr.loaded_info().on_load.map(|mfa| mfa.function);
        assert_eq!(
            fn_name.map(|a| a.as_str().to_string()),
            Some("init".to_string()),
            "on_load function must be detected from the Code-chunk instruction"
        );
    }

    #[test]
    fn on_load_function_absent_when_no_directive() {
        let repr = factorial_repr();
        assert!(
            repr.loaded_info().on_load.is_none(),
            "a module without -on_load must report no on_load function"
        );
    }
}
