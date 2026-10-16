//! Callable generation records, leases, observers, and the purge protocol state.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};

use dreamvm_loader::LoadedModuleInfo;
use erly_symbols::Atom;
use thiserror::Error;

use crate::ActivatedExecutionModule;

use super::*;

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
pub(super) struct CallableGenerationIdentity {
    pub(super) code_server: NonZeroU64,
    pub(super) generation: NonZeroU64,
}

/// Immutable owner of one exact callable module generation.
///
/// The code server retains the registry Arc. Each admitted activation receives
/// one additional Arc inside [`CallableGenerationLease`]. A raw module owner,
/// module name, or digest cannot reconstruct this record.
pub(super) struct CallableGenerationRecord {
    pub(super) identity: CallableGenerationIdentity,
    pub(super) module: Arc<ActivatedExecutionModule>,
}

impl std::fmt::Debug for CallableGenerationRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallableGenerationRecord")
            .field("module", &self.module.module().module_name())
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

/// One exact callable generation's admission of one activation.
///
/// The lease is move-only and never exposes its generation record or registry
/// owner. Its module projection is borrowed for interpreter dispatch. The
/// projection does not grant a callable lease and cannot be used to construct
/// a raw owner or cache.
#[doc(hidden)]
#[must_use = "an admitted activation must retain its callable-generation lease"]
pub struct CallableGenerationLease {
    pub(super) record: Arc<CallableGenerationRecord>,
}

impl CallableGenerationLease {
    /// Observe this exact generation without retaining an activation.
    pub fn observe(&self) -> CallableGenerationObserver {
        CallableGenerationObserver {
            record: Arc::downgrade(&self.record),
        }
    }

    /// Borrow the exact module this activation may execute.
    pub fn module(&self) -> &ActivatedExecutionModule {
        &self.record.module
    }
}

/// Passive identity and lifetime observation of an original callable generation.
///
/// This weak observation cannot recover a module or admit execution.
#[doc(hidden)]
pub struct CallableGenerationObserver {
    pub(super) record: Weak<CallableGenerationRecord>,
}

impl CallableGenerationObserver {
    /// Compare with the exact allocation retained by an admitted activation.
    pub fn matches(&self, lease: &CallableGenerationLease) -> bool {
        core::ptr::eq(self.record.as_ptr(), Arc::as_ptr(&lease.record))
    }

    /// Observe whether the original generation still has a strong owner.
    ///
    /// This result may become stale immediately and grants no admission.
    pub fn is_alive(&self) -> bool {
        self.record.strong_count() != 0
    }
}

impl std::fmt::Debug for CallableGenerationLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallableGenerationLease")
            .field("module", &self.record.module.module().module_name())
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
    pub(super) identity: CallableGenerationIdentity,
    pub(super) module: Arc<ActivatedExecutionModule>,
}

impl OldCodeScanIdentity {
    /// Whether a Direct holder names the exact old module object.
    pub fn matches_direct_module(&self, module: &ActivatedExecutionModule) -> bool {
        std::ptr::eq(self.module.as_ref(), module)
    }

    /// Whether `lease` belongs to this exact code server and generation.
    pub fn matches_callable_lease(&self, lease: &CallableGenerationLease) -> bool {
        self.identity == lease.record.identity
    }

    /// Whether a pending on-load execution lease belongs to this exact
    /// generation after the rejected candidate moved into the old purge lane.
    pub fn matches_pending_on_load_lease(&self, lease: &PendingOnLoadExecutionLease) -> bool {
        self.identity == lease.record.identity
    }
}

impl std::fmt::Debug for OldCodeScanIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OldCodeScanIdentity")
            .field("module", &self.module.module().module_name())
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
    pub(super) resolution: tokio::sync::watch::Receiver<Option<CallablePurgeResolution>>,
    pub(super) control: Arc<CallablePurgeControl>,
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
    pub(super) module: Atom,
    pub(super) code_server: NonZeroU64,
    pub(super) generation: NonZeroU64,
    pub(super) attempt: NonZeroU64,
    pub(super) control: Arc<CallablePurgeControl>,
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
    /// An out-of-lock module activation claim owns the mutation lane.
    ActivationReserved(ModuleActivationRetry),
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
    /// Mutation permission refused before the caller's token was withdrawn.
    #[error(transparent)]
    Permission(#[from] crate::CodePermissionRejection),
    /// The caller's token owner is empty.
    #[error("callable purge token is absent")]
    MissingToken,
    /// The token was issued by another CodeServer.
    #[error("the callable purge token belongs to another code server")]
    ForeignCodeServer,
    /// The old slot no longer carries this exact generation and purge attempt.
    #[error("the callable purge token is stale")]
    Stale,
}

/// Why a failed `on_load` candidate could not enter hard-purge preparation.
///
/// The operation is module-keyed because OTP's `prepare_on_load` BIF resolves
/// `Module::on_load` under the global code-operation permission. Rejection is
/// detected before the new attempt changes the pending candidate, old lane,
/// or purge-attempt cursor. A previous abandoned token may first have its
/// already-terminal lane change physically reconciled.
#[doc(hidden)]
#[derive(Debug, Clone, Error)]
pub enum PrepareFailedOnLoadPurgeError {
    /// Mutation permission refused before any candidate or old-lane changes.
    #[error(transparent)]
    Permission(#[from] crate::CodePermissionRejection),
    /// VM shutdown closed the code server to new operations.
    #[error("code server is closed")]
    CodeServerClosed,
    /// An out-of-lock activation claim owns this module's mutation lane.
    #[error("module {module} has an activation reservation")]
    ActivationReserved {
        /// Reserved module name.
        module: Atom,
        /// Exact lock-held reservation observation.
        retry: ModuleActivationRetry,
    },
    /// The module name is neither logically registered nor preloaded.
    #[error("module {module} is not registered")]
    NoModule {
        /// Module name that has no live code-server registration.
        module: Atom,
    },
    /// The module no longer has the failed pending candidate.
    #[error("module {module} has no pending candidate")]
    NoCandidate {
        /// Module whose candidate is absent or was already moved.
        module: Atom,
    },
    /// The pending candidate has no `on_load` entry.
    #[error("module {module} has no pending on_load function")]
    NoOnLoad {
        /// Module whose pending candidate is not an on-load generation.
        module: Atom,
    },
    /// `finish_after_on_load(Mod, false)` has not rejected the candidate.
    #[error("pending on_load candidate for module {module} has not failed")]
    NotFailed {
        /// Module whose candidate still awaits an on-load result.
        module: Atom,
    },
    /// The candidate still has an out-of-lock NIF initialization callback.
    #[error("pending on_load candidate for module {module} has a NIF load in flight")]
    NifLoadInFlight {
        /// Module whose pending NIF state is not terminal.
        module: Atom,
    },
    /// Another purge operation already owns the visible old lane.
    #[error("module {module} already has a purge in progress")]
    PurgeInProgress {
        /// Module whose old lane cannot be displaced safely.
        module: Atom,
    },
    /// This server exhausted its nonwrapping purge-attempt identity space.
    #[error("callable purge attempt identity space is exhausted")]
    AttemptIdentityExhausted,
}

impl PartialEq for PrepareFailedOnLoadPurgeError {
    fn eq(&self, other: &Self) -> bool {
        use PrepareFailedOnLoadPurgeError as Error;

        match (self, other) {
            (Error::CodeServerClosed, Error::CodeServerClosed)
            | (Error::AttemptIdentityExhausted, Error::AttemptIdentityExhausted) => true,
            (
                Error::ActivationReserved { module: left, .. },
                Error::ActivationReserved { module: right, .. },
            )
            | (Error::NoModule { module: left }, Error::NoModule { module: right })
            | (Error::NoCandidate { module: left }, Error::NoCandidate { module: right })
            | (Error::NoOnLoad { module: left }, Error::NoOnLoad { module: right })
            | (Error::NotFailed { module: left }, Error::NotFailed { module: right })
            | (Error::NifLoadInFlight { module: left }, Error::NifLoadInFlight { module: right })
            | (Error::PurgeInProgress { module: left }, Error::PurgeInProgress { module: right }) => {
                left == right
            }
            _ => false,
        }
    }
}

impl Eq for PrepareFailedOnLoadPurgeError {}

#[derive(Debug)]
pub(super) enum CallableOldGeneration {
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

/// Complete old-generation lane displaced by `prepare_on_load`.
///
/// OTP retains this as `purge_state.saved_old` while the rejected on-load
/// generation temporarily occupies `Module::old`. DREAM keeps every piece of
/// generation-coupled registry state together so completion cannot restore
/// code with mismatched metadata or authority.
#[derive(Debug)]
pub(super) struct SavedOldGeneration {
    pub(super) module: Option<Arc<ActivatedExecutionModule>>,
    pub(super) info: Option<LoadedModuleInfo>,
    pub(super) source_path: Option<LoadedFilename>,
    pub(super) nif: Option<ModuleNifBinding>,
    pub(super) native_generation_record: Option<Arc<GenerationRecord>>,
    pub(super) native_generation: Option<CommittedGenerationSeal>,
    pub(super) callable: Option<CallableOldGeneration>,
}

pub(super) const CALLABLE_PURGE_PENDING: u8 = 0;
pub(super) const CALLABLE_PURGE_KILLING: u8 = 1;
pub(super) const CALLABLE_PURGE_ABORTED: u8 = 2;
pub(super) const CALLABLE_PURGE_COMPLETED: u8 = 3;

#[derive(Debug)]
pub(super) struct CallablePurgeControl {
    state: AtomicU8,
    pub(super) resolution: tokio::sync::watch::Sender<Option<CallablePurgeResolution>>,
    resolution_waiters: Mutex<Vec<Weak<tokio::sync::Notify>>>,
}

impl CallablePurgeControl {
    pub(super) fn new() -> Self {
        let (resolution, _) = tokio::sync::watch::channel(None);
        Self {
            state: AtomicU8::new(CALLABLE_PURGE_PENDING),
            resolution,
            resolution_waiters: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn current(&self) -> Option<CallablePurgeResolution> {
        match self.state.load(Ordering::Acquire) {
            CALLABLE_PURGE_PENDING | CALLABLE_PURGE_KILLING => None,
            CALLABLE_PURGE_ABORTED => Some(CallablePurgeResolution::Aborted),
            CALLABLE_PURGE_COMPLETED => Some(CallablePurgeResolution::Completed),
            _ => unreachable!("the private callable purge state is closed"),
        }
    }

    pub(super) fn resolve(&self, resolution: CallablePurgeResolution) -> bool {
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

    pub(super) fn claim_killing(&self) -> bool {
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
    pub(super) fn record(&self) -> &Arc<CallableGenerationRecord> {
        match self {
            Self::Old(record)
            | Self::PurgePending { record, .. }
            | Self::PurgeKilling { record, .. } => record,
        }
    }

    pub(super) fn lifecycle(&self) -> CallableGenerationLifecycle {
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

    pub(super) fn is_retiring(&self) -> bool {
        matches!(
            self,
            Self::PurgeKilling { control, .. }
                if control.current() == Some(CallablePurgeResolution::Completed)
        )
    }

    pub(super) fn has_live_leases(&self) -> bool {
        Arc::strong_count(self.record()) > 1
    }

    pub(super) fn is_logically_resident(&self) -> bool {
        !self.is_retiring() || self.has_live_leases()
    }

    pub(super) fn restore_to_current(self) -> Arc<CallableGenerationRecord> {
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
