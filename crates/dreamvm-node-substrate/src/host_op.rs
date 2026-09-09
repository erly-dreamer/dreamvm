//! Typed effects from native hosts to the scheduler.
//!
//! A native host cannot borrow the scheduler-owned ProcessState or resident
//! Store. It sends a [`HostOp`] instead, using [`HostOpSender`]. The sender
//! preserves channel order and wakes an idle scheduler after a successful
//! enqueue. The scheduler drains each value while it owns both authorities.
//!
//! Effects retain DREAM identity provenance. The default runtime carries
//! detached DREAM terms. The selected runtime instead carries move-only
//! semantic sources and constructs resident terms only after scheduler
//! admission. Canonical identities are imported at the native boundary before
//! an effect becomes visible to the scheduler.

use dreamvm_bif_traits::Sig;
use dreamvm_messaging::{ProcessEffectError, ReplyScope};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_messaging::{
    SelectedNodeMessageSource, SelectedNodeReplyPreparation, SelectedNodeReplySource,
    runtime::ReplyTarget,
};
use dreamvm_process::{DirectoryGeneration, PidDirectory};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::RustPanicMessage;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, PreparedTermBuildPlan};
use dreamvm_term::{Pid, Ref, VmIdentityDomain};
use erly_symbols::{Atom, NodeName};

use crate::{EvalArgs, LiveNodeIdentity};

/// Shared admission fence for scheduler-owned native ingress.
///
/// The gate is held across the open check and channel enqueue. Scheduler
/// shutdown can therefore close it before swapping receivers without racing a
/// producer that observed an earlier open state.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct SelectedIngressGate(std::sync::Arc<std::sync::Mutex<bool>>);

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedIngressGate {
    #[must_use]
    pub fn new() -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(true)))
    }

    /// Run one enqueue while shutdown admission remains open.
    ///
    /// Returns `None` once shutdown seals this gate.
    pub fn with_open<R>(&self, enqueue: impl FnOnce() -> R) -> Option<R> {
        let open = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*open {
            return None;
        }
        Some(enqueue())
    }

    /// Seal all current and future clones before scheduler-owned receivers are
    /// drained.
    pub fn close(&self) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Default for SelectedIngressGate {
    fn default() -> Self {
        Self::new()
    }
}

/// Opaque bounded scheduler ingress joined to the selected shutdown fence.
///
/// Capacity may be reserved without holding the synchronous shutdown mutex.
/// The resulting permit rechecks the gate while publishing, so a permit which
/// predates shutdown either publishes before the sealed drain or returns its
/// exact operation to the caller.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct SelectedBoundedHostOpSender {
    sender: tokio::sync::mpsc::Sender<HostOp>,
    gate: SelectedIngressGate,
}

/// Exact host operation rejected before scheduler publication.
///
/// The recovery envelope is pointer-sized. Dropping it without recovering the
/// operation retires the complete value under panic containment.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a rejected host operation must be recovered or retired"]
pub struct SelectedHostOpRejected(Option<Box<HostOp>>);

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedHostOpRejected {
    fn new(op: HostOp) -> Self {
        Self(Some(Box::new(op)))
    }

    /// Recover the exact operation rejected before scheduler publication.
    ///
    /// # Panics
    ///
    /// Panics only if an internal caller violates the one-shot recovery
    /// invariant after taking the operation.
    #[must_use]
    pub fn into_op(mut self) -> HostOp {
        *self
            .0
            .take()
            .expect("one rejected HostOp is recovered once")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for SelectedHostOpRejected {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedHostOpRejected")
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for SelectedHostOpRejected {
    fn drop(&mut self) {
        let Some(op) = self.0.take() else {
            return;
        };
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(op)))
            && let Err(replacement) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
        {
            std::mem::forget(replacement);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedBoundedHostOpTryFailure {
    Full(SelectedHostOpRejected),
    Closed(SelectedHostOpRejected),
}

/// Bounded-ingress refusal with exact, pointer-sized operation recovery.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a rejected bounded HostOp must be recovered or retired"]
pub struct SelectedBoundedHostOpTryError(Box<SelectedBoundedHostOpTryFailure>);

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedBoundedHostOpTryError {
    fn full(op: HostOp) -> Self {
        Self(Box::new(SelectedBoundedHostOpTryFailure::Full(
            SelectedHostOpRejected::new(op),
        )))
    }

    fn closed(op: HostOp) -> Self {
        Self(Box::new(SelectedBoundedHostOpTryFailure::Closed(
            SelectedHostOpRejected::new(op),
        )))
    }

    /// Whether capacity, rather than shutdown, refused the operation.
    #[must_use]
    pub fn is_full(&self) -> bool {
        matches!(&*self.0, SelectedBoundedHostOpTryFailure::Full(_))
    }

    /// Recover the exact operation rejected before scheduler publication.
    #[must_use]
    pub fn into_op(self) -> HostOp {
        match *self.0 {
            SelectedBoundedHostOpTryFailure::Full(rejected)
            | SelectedBoundedHostOpTryFailure::Closed(rejected) => rejected.into_op(),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for SelectedBoundedHostOpTryError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedBoundedHostOpTryError")
            .field("full", &self.is_full())
            .finish()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedBoundedHostOpSender {
    #[must_use]
    pub fn new(sender: tokio::sync::mpsc::Sender<HostOp>, gate: SelectedIngressGate) -> Self {
        Self { sender, gate }
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.sender.is_closed() || self.gate.with_open(|| ()).is_none()
    }

    /// Reserve bounded capacity without crossing the shutdown fence.
    ///
    /// # Errors
    ///
    /// Returns a channel error when the scheduler has closed bounded ingress.
    pub async fn reserve(
        &self,
    ) -> Result<SelectedBoundedHostOpPermit<'_>, tokio::sync::mpsc::error::SendError<()>> {
        let permit = self.sender.reserve().await?;
        Ok(SelectedBoundedHostOpPermit {
            permit: Some(permit),
            gate: self.gate.clone(),
        })
    }

    /// Wait for capacity, then publish one operation through the shutdown
    /// fence.
    ///
    /// # Errors
    ///
    /// Returns a pointer-sized envelope containing the exact operation when
    /// bounded ingress closes or shutdown seals admission.
    pub async fn send(&self, op: HostOp) -> Result<(), SelectedHostOpRejected> {
        let permit = match self.reserve().await {
            Ok(permit) => permit,
            Err(_) => return Err(SelectedHostOpRejected::new(op)),
        };
        permit.send(op)
    }

    /// Attempt immediate publication through the bounded shutdown fence.
    ///
    /// # Errors
    ///
    /// Returns a pointer-sized error which distinguishes capacity refusal
    /// from closed ingress and preserves the exact operation.
    ///
    /// # Panics
    ///
    /// Panics only if the internal one-shot operation slot is unexpectedly
    /// empty while this method owns it.
    pub fn try_send(&self, op: HostOp) -> Result<(), SelectedBoundedHostOpTryError> {
        let mut pending = Some(op);
        let mut full = false;
        match self.gate.with_open(|| {
            match self.sender.try_send(
                pending
                    .take()
                    .expect("one gated bounded HostOp publication"),
            ) {
                Ok(()) => true,
                Err(tokio::sync::mpsc::error::TrySendError::Full(op)) => {
                    full = true;
                    pending = Some(op);
                    false
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(op)) => {
                    pending = Some(op);
                    false
                }
            }
        }) {
            Some(true) => Ok(()),
            Some(false) => {
                let op = pending
                    .take()
                    .expect("a bounded refusal preserves its exact HostOp");
                if full {
                    Err(SelectedBoundedHostOpTryError::full(op))
                } else {
                    Err(SelectedBoundedHostOpTryError::closed(op))
                }
            }
            None => Err(SelectedBoundedHostOpTryError::closed(
                pending
                    .take()
                    .expect("a sealed bounded gate preserves its HostOp"),
            )),
        }
    }

    /// Wait synchronously for capacity, then publish through the shutdown
    /// fence.
    ///
    /// # Errors
    ///
    /// Returns a pointer-sized envelope containing the exact operation when
    /// bounded ingress closes or shutdown seals admission.
    pub fn blocking_send(&self, op: HostOp) -> Result<(), SelectedHostOpRejected> {
        loop {
            match self.sender.try_reserve() {
                Ok(permit) => {
                    return SelectedBoundedHostOpPermit {
                        permit: Some(permit),
                        gate: self.gate.clone(),
                    }
                    .send(op);
                }
                Err(tokio::sync::mpsc::error::TrySendError::Full(())) => {
                    if self.gate.with_open(|| ()).is_none() {
                        return Err(SelectedHostOpRejected::new(op));
                    }
                    std::thread::yield_now();
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(())) => {
                    return Err(SelectedHostOpRejected::new(op));
                }
            }
        }
    }
}

/// One reserved bounded slot whose final publication remains shutdown-fenced.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedBoundedHostOpPermit<'sender> {
    permit: Option<tokio::sync::mpsc::Permit<'sender, HostOp>>,
    gate: SelectedIngressGate,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedBoundedHostOpPermit<'_> {
    /// Publish the reserved operation through the shutdown fence.
    ///
    /// # Errors
    ///
    /// Returns a pointer-sized envelope containing the exact operation when
    /// shutdown sealed admission after capacity was reserved.
    pub fn send(mut self, op: HostOp) -> Result<(), SelectedHostOpRejected> {
        let mut pending = Some(op);
        self.gate
            .with_open(|| {
                self.permit
                    .take()
                    .expect("one bounded permit publishes once")
                    .send(pending.take().expect("one bounded HostOp publication"));
            })
            .ok_or_else(|| {
                SelectedHostOpRejected::new(
                    pending
                        .take()
                        .expect("a sealed permit preserves its exact HostOp"),
                )
            })
    }
}

/// Maximum semantic nodes accepted by one selected native-host send.
#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_HOST_SEND_MAX_TERMS: usize = 65_536;

/// Maximum scalar bytes accepted by one selected native-host send.
#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_HOST_SEND_MAX_SCALAR_BYTES: usize = 32 * 1024 * 1024;

/// Send-safe semantic source for one resident native-host message.
///
/// The source owns one arbitrary thread-safe typed encoder, including its
/// destructors and owned-term roles. It crosses the HostOp channel without a
/// resident word, heap borrow, or [`PreparedTermBuildPlan`]. The scheduler
/// prepares the lexical plan only after retaining the exact sender generation
/// and destination authority. Borrowed payloads, `Rc` values, and encoders
/// tied to thread-local state are deliberately excluded by the source's
/// `Send + 'static` boundary.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a selected host send source must be prepared or retired"]
pub struct SelectedHostSendSource {
    source: SelectedHostSendSourceKind,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedHostSendSourceKind {
    Etf(dreamvm_etf::SelectedEtfTermBuildRecipe),
    Typed(SelectedNodeMessageSource),
    Reply(SelectedNodeReplySource),
    RustPanic(RustPanicMessage),
}

/// Rootless terminal reason produced by one selected native process home.
///
/// The source may cross from an async task or OS thread into the scheduler,
/// but never contains a resident word, heap borrow, prepared lexical plan, or
/// detached compatibility term. Its semantic arm may move one immutable
/// `OwnedTerm` encoder, but the source never clones that owner or creates a
/// second reason authority. The scheduler builds the exact immutable reason
/// only after it retains the destination process and its complete root
/// inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a selected native exit source must be published or retired"]
pub struct SelectedNativeExitSource {
    kind: SelectedNativeExitSourceKind,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedNativeExitSourceKind {
    Normal,
    Kill,
    SystemLimit,
    Semantic(SelectedHostSendSource),
    RustPanic(RustPanicMessage),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeExitSource {
    /// Compile one structurally validated ETF reason into a bounded semantic
    /// source for later generation-bound scheduler admission.
    #[doc(hidden)]
    pub fn from_etf(
        reason: &erly_etf::Term,
        identity_domain: &VmIdentityDomain,
    ) -> Result<Self, dreamvm_etf::SelectedEtfTermBuildRecipeFailure> {
        SelectedHostSendSource::from_etf(reason, identity_domain).map(|source| Self {
            kind: SelectedNativeExitSourceKind::Semantic(source),
        })
    }

    /// Retain an arbitrary typed terminal reason for scheduler-local encoding.
    pub fn from_typed<T: dreamvm_messaging::runtime::Encode + Send + 'static>(reason: T) -> Self {
        Self {
            kind: SelectedNativeExitSourceKind::Semantic(SelectedHostSendSource::from_typed(
                reason,
            )),
        }
    }

    /// Construct a clean native-process terminal.
    pub const fn normal() -> Self {
        Self {
            kind: SelectedNativeExitSourceKind::Normal,
        }
    }

    /// Construct an untrappable owner termination, observed by peers as
    /// `killed`.
    pub const fn kill() -> Self {
        Self {
            kind: SelectedNativeExitSourceKind::Kill,
        }
    }

    /// Construct one bounded runtime-containment terminal.
    pub const fn system_limit() -> Self {
        Self {
            kind: SelectedNativeExitSourceKind::SystemLimit,
        }
    }

    /// Retain `{shutdown, Reason}` for supervisor-compatible graceful stop.
    pub fn shutdown<T: dreamvm_messaging::runtime::Encode + Send + 'static>(reason: T) -> Self {
        Self::from_typed((Atom::known("shutdown"), reason))
    }

    /// Retain an arbitrary abnormal native-process exit reason.
    pub fn stop<T: dreamvm_messaging::runtime::Encode + Send + 'static>(reason: T) -> Self {
        Self::from_typed(reason)
    }

    /// Retain one bounded panic message without constructing a term off-slot.
    pub fn rust_panic(message: &str) -> Self {
        Self {
            kind: SelectedNativeExitSourceKind::RustPanic(RustPanicMessage::new(message)),
        }
    }

    #[doc(hidden)]
    pub fn is_normal(&self) -> bool {
        matches!(&self.kind, SelectedNativeExitSourceKind::Normal)
    }

    #[doc(hidden)]
    pub fn is_kill(&self) -> bool {
        matches!(&self.kind, SelectedNativeExitSourceKind::Kill)
    }

    #[doc(hidden)]
    pub fn is_system_limit(&self) -> bool {
        matches!(&self.kind, SelectedNativeExitSourceKind::SystemLimit)
    }

    /// Convert an unpublished terminal into the ordinary selected build
    /// source after scheduler admission.
    ///
    #[doc(hidden)]
    pub fn into_host_send_source(self) -> SelectedHostSendSource {
        match self.kind {
            SelectedNativeExitSourceKind::Normal => {
                SelectedHostSendSource::from_typed(Atom::known("normal"))
            }
            SelectedNativeExitSourceKind::Kill => {
                SelectedHostSendSource::from_typed(Atom::known("killed"))
            }
            SelectedNativeExitSourceKind::SystemLimit => {
                SelectedHostSendSource::from_typed(Atom::known("system_limit"))
            }
            SelectedNativeExitSourceKind::Semantic(source) => source,
            SelectedNativeExitSourceKind::RustPanic(message) => SelectedHostSendSource {
                source: SelectedHostSendSourceKind::RustPanic(message),
            },
        }
    }

    /// Retire an unpublished terminal source and preserve the first hostile
    /// semantic-source destructor incident.
    #[doc(hidden)]
    pub fn retire_with_incident(self) -> Option<dreamvm_messaging::SelectedNodeReplyPanic> {
        match self.kind {
            SelectedNativeExitSourceKind::Semantic(source) => source.retire_with_incident(),
            SelectedNativeExitSourceKind::Normal
            | SelectedNativeExitSourceKind::Kill
            | SelectedNativeExitSourceKind::SystemLimit
            | SelectedNativeExitSourceKind::RustPanic(_) => None,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for SelectedNativeExitSource {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let kind = match &self.kind {
            SelectedNativeExitSourceKind::Normal => "Normal",
            SelectedNativeExitSourceKind::Kill => "Kill",
            SelectedNativeExitSourceKind::SystemLimit => "SystemLimit",
            SelectedNativeExitSourceKind::Semantic(_) => "Semantic",
            SelectedNativeExitSourceKind::RustPanic(_) => "RustPanic",
        };
        formatter
            .debug_tuple("SelectedNativeExitSource")
            .field(&kind)
            .finish()
    }
}

/// Opaque generation-bound ingress payload for one selected native terminal.
///
/// Only the source-recovering resident methods can construct this wrapper, so
/// generic resident operation ingress cannot bypass generation admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedNativeExitEnvelope(SelectedNativeExitSource);

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeExitEnvelope {
    #[doc(hidden)]
    pub fn into_source(self) -> SelectedNativeExitSource {
        self.0
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for SelectedNativeExitEnvelope {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedNativeExitEnvelope")
            .finish_non_exhaustive()
    }
}

/// Send-safe source for one callback-requested hosted exit reason.
///
/// Raw facade callbacks contribute ETF while typed callbacks can transfer an
/// already-owned reason. Both forms remain outside resident execution words
/// until the scheduler has retained the exact host generation and root scope.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a selected hosted-exit source must be prepared or retired"]
pub enum SelectedHostedExitSource {
    /// Structurally validated ETF from a raw facade callback.
    Etf(SelectedHostSendSource),
    /// Exact immutable owner from a typed callback.
    Owned(OwnedTerm),
    /// Send-safe semantic value built under the resident's complete root
    /// inventory before the host termination callback runs.
    Semantic(SelectedHostSendSource),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedHostedExitSource {
    /// Compile one raw facade reason into a bounded semantic source.
    #[doc(hidden)]
    pub fn from_etf(
        source: &erly_etf::Term,
        identity_domain: &VmIdentityDomain,
    ) -> Result<Self, dreamvm_etf::SelectedEtfTermBuildRecipeFailure> {
        SelectedHostSendSource::from_etf(source, identity_domain).map(Self::Etf)
    }

    /// Retain one typed callback's exact reason owner.
    #[doc(hidden)]
    pub fn from_owned(source: OwnedTerm) -> Self {
        Self::Owned(source)
    }

    /// Retain one typed semantic exit reason for scheduler-local construction.
    #[doc(hidden)]
    pub fn from_typed<T: dreamvm_messaging::runtime::Encode + Send + 'static>(source: T) -> Self {
        Self::Semantic(SelectedHostSendSource::from_typed(source))
    }

    /// Retire an unpublished hosted-exit source under its semantic owner's
    /// containment contract.
    #[doc(hidden)]
    pub fn retire_with_incident(self) -> Option<dreamvm_messaging::SelectedNodeReplyPanic> {
        match self {
            Self::Etf(source) | Self::Semantic(source) => source.retire_with_incident(),
            Self::Owned(source) => {
                drop(source);
                None
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for SelectedHostedExitSource {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedHostedExitSource")
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedHostSendSource {
    /// Compile one structurally validated ETF value into a bounded semantic
    /// source before it becomes visible to the scheduler.
    #[doc(hidden)]
    pub fn from_etf(
        source: &erly_etf::Term,
        identity_domain: &VmIdentityDomain,
    ) -> Result<Self, dreamvm_etf::SelectedEtfTermBuildRecipeFailure> {
        dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
            source,
            identity_domain,
            dreamvm_etf::SelectedEtfTermBuildLimits::new(
                SELECTED_HOST_SEND_MAX_TERMS,
                SELECTED_HOST_SEND_MAX_SCALAR_BYTES,
            ),
        )
        .map(|recipe| Self {
            source: SelectedHostSendSourceKind::Etf(recipe),
        })
    }

    /// Retain one typed semantic value for scheduler-local construction.
    #[doc(hidden)]
    pub fn from_typed<T: dreamvm_messaging::runtime::Encode + Send + 'static>(source: T) -> Self {
        Self {
            source: SelectedHostSendSourceKind::Typed(SelectedNodeMessageSource::new(source)),
        }
    }

    /// Retain one already-scoped reply source for the off-VM send lane.
    #[doc(hidden)]
    pub fn from_reply_source(source: SelectedNodeReplySource) -> Self {
        Self {
            source: SelectedHostSendSourceKind::Reply(source),
        }
    }

    /// Prepare one scheduler-local lexical plan without consuming the source
    /// on recoverable allocation pressure.
    #[doc(hidden)]
    pub fn prepare(&mut self) -> SelectedHostSendPreparation {
        match &mut self.source {
            SelectedHostSendSourceKind::Etf(recipe) => match recipe.prepare_plan() {
                Ok(plan) => SelectedHostSendPreparation::Ready {
                    owned: Vec::new(),
                    plan,
                    retirement_incident: false,
                },
                Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                    SelectedHostSendPreparation::Retry
                }
                Err(_) => SelectedHostSendPreparation::Fatal { incident: None },
            },
            SelectedHostSendSourceKind::Typed(source) => match source.prepare() {
                SelectedNodeReplyPreparation::Ready {
                    recipe,
                    retirement_incident,
                } => {
                    let (owned, plan) = recipe.into_parts();
                    SelectedHostSendPreparation::Ready {
                        owned,
                        plan,
                        retirement_incident,
                    }
                }
                SelectedNodeReplyPreparation::Retry(_) => SelectedHostSendPreparation::Retry,
                SelectedNodeReplyPreparation::Fatal {
                    rejection: _,
                    incident,
                } => SelectedHostSendPreparation::Fatal { incident },
            },
            SelectedHostSendSourceKind::Reply(source) => match source.prepare() {
                SelectedNodeReplyPreparation::Ready {
                    recipe,
                    retirement_incident,
                } => {
                    let (owned, plan) = recipe.into_parts();
                    SelectedHostSendPreparation::Ready {
                        owned,
                        plan,
                        retirement_incident,
                    }
                }
                SelectedNodeReplyPreparation::Retry(_) => SelectedHostSendPreparation::Retry,
                SelectedNodeReplyPreparation::Fatal {
                    rejection: _,
                    incident,
                } => SelectedHostSendPreparation::Fatal { incident },
            },
            SelectedHostSendSourceKind::RustPanic(message) => {
                let bytes = match message.try_snapshot_bytes() {
                    Ok(bytes) => bytes,
                    Err(_) => return SelectedHostSendPreparation::Retry,
                };
                let mut source = SelectedNodeMessageSource::new((
                    Atom::known("rust_panic"),
                    dreamvm_nif::Bytes::from(bytes),
                ));
                match source.prepare() {
                    SelectedNodeReplyPreparation::Ready {
                        recipe,
                        retirement_incident,
                    } => {
                        let (owned, plan) = recipe.into_parts();
                        SelectedHostSendPreparation::Ready {
                            owned,
                            plan,
                            retirement_incident,
                        }
                    }
                    SelectedNodeReplyPreparation::Retry(_) => SelectedHostSendPreparation::Retry,
                    SelectedNodeReplyPreparation::Fatal {
                        rejection: _,
                        incident,
                    } => SelectedHostSendPreparation::Fatal { incident },
                }
            }
        }
    }

    /// Retire the exact semantic source and return its first contained panic.
    #[doc(hidden)]
    pub fn retire_with_incident(self) -> Option<dreamvm_messaging::SelectedNodeReplyPanic> {
        match self.source {
            SelectedHostSendSourceKind::Etf(recipe) => {
                drop(recipe);
                None
            }
            SelectedHostSendSourceKind::Typed(source) => source.retire_with_incident(),
            SelectedHostSendSourceKind::Reply(source) => source.retire_with_incident(),
            SelectedHostSendSourceKind::RustPanic(message) => {
                drop(message);
                None
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for SelectedHostSendSource {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedHostSendSource")
            .finish_non_exhaustive()
    }
}

/// Scheduler-local preparation result for one selected host send.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a selected host send preparation must be settled"]
pub enum SelectedHostSendPreparation {
    /// The complete destination-local build plan is ready.
    Ready {
        /// Canonical roles retained until resident construction completes.
        owned: Vec<OwnedTerm>,
        /// Complete destination-local build plan.
        plan: PreparedTermBuildPlan,
        /// Source retirement observed a contained destructor incident.
        retirement_incident: bool,
    },
    /// Recoverable planning allocation pressure retained the exact source.
    Retry,
    /// A structural invariant rejected the already validated recipe.
    Fatal {
        /// First retained source-retirement panic, if any.
        incident: Option<dreamvm_messaging::SelectedNodeReplyPanic>,
    },
}

/// A Send-safe semantic request which can seal its lexical plan on the
/// scheduler thread.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub trait SelectedOffVmCallRecipe: Send + 'static {
    /// Consume this exact source into canonical roles and one lexical plan.
    fn try_seal(
        self: Box<Self>,
    ) -> Result<(Vec<OwnedTerm>, PreparedTermBuildPlan), SelectedOffVmCallRecipeSealFailure>;
}

/// Failure while sealing one selected off-VM call on its destination
/// scheduler.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum SelectedOffVmCallRecipeSealFailure {
    /// Transient storage pressure returned the exact semantic source.
    Retry(Box<dyn SelectedOffVmCallRecipe>),
    /// The encoder rejected or panicked and retired its source.
    Fatal,
}

/// Move-only request carrier for one selected off-VM `gen_call`.
///
/// This carrier crosses the HostOp channel without a lexical build plan. The
/// scheduler seals that non-Send plan only after receipt and retains the
/// resulting roles and plan across publication retry.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "an off-VM call source must seal, retry, or retire"]
pub struct OffVmCallSource {
    recipe: Box<dyn SelectedOffVmCallRecipe>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for OffVmCallSource {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("OffVmCallSource")
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl OffVmCallSource {
    /// Erase one Send-safe semantic encoder for bounded HostOp ingress.
    #[doc(hidden)]
    pub fn new(recipe: impl SelectedOffVmCallRecipe) -> Self {
        Self {
            recipe: Box::new(recipe),
        }
    }

    /// Seal one lexical plan on the scheduler thread.
    #[doc(hidden)]
    pub fn try_seal(
        self,
    ) -> Result<(Vec<OwnedTerm>, PreparedTermBuildPlan), SelectedOffVmCallSealFailure> {
        match self.recipe.try_seal() {
            Ok(parts) => Ok(parts),
            Err(SelectedOffVmCallRecipeSealFailure::Retry(recipe)) => {
                Err(SelectedOffVmCallSealFailure::Retry(Self { recipe }))
            }
            Err(SelectedOffVmCallRecipeSealFailure::Fatal) => {
                Err(SelectedOffVmCallSealFailure::Fatal)
            }
        }
    }
}

/// Public-source result of scheduler-local off-VM call recipe sealing.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum SelectedOffVmCallSealFailure {
    /// Retry with the exact semantic source.
    Retry(OffVmCallSource),
    /// The semantic source was contained and retired.
    Fatal,
}

/// Detached compatibility carrier retained by the default runtime.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type OffVmCallSource = OffHeapTerm;

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_node_reply_source(source: SelectedNodeReplySource) {
    let Some(incident) = source.retire_with_incident() else {
        return;
    };
    if let Err(replacement) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
    {
        std::mem::forget(replacement);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_host_send_source(source: SelectedHostSendSource) {
    let Some(incident) = source.retire_with_incident() else {
        return;
    };
    if let Err(replacement) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
    {
        std::mem::forget(replacement);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_hosted_exit_source(source: SelectedHostedExitSource) {
    let Some(incident) = source.retire_with_incident() else {
        return;
    };
    if let Err(replacement) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
    {
        std::mem::forget(replacement);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_native_exit_source(source: SelectedNativeExitSource) {
    let Some(incident) = source.retire_with_incident() else {
        return;
    };
    if let Err(replacement) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
    {
        std::mem::forget(replacement);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_apply_mfa_source(source: crate::SelectedApplyMfaSource) {
    if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
        && let Err(replacement) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
    {
        std::mem::forget(replacement);
    }
}

/// A trusted host-effect sender that wakes the scheduler after queueing work.
///
/// The underlying channel remains the unbounded `std::sync::mpsc` lane used by
/// compiled-in hosts. The optional notify is the scheduler's idle wake: a host
/// callback may finish after the scheduler has parked, so queueing without a
/// wake would leave the effect waiting for the park timeout.
#[derive(Clone)]
pub struct HostOpSender {
    tx: std::sync::mpsc::Sender<HostOp>,
    notify: Option<std::sync::Arc<tokio::sync::Notify>>,
    reply_scope: ReplyScope,
    live_node: LiveNodeIdentity,
    pid_directory: Option<std::sync::Arc<PidDirectory>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    ingress_gate: Option<SelectedIngressGate>,
}

/// The scheduler dropped its trusted host-effect receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostOpSendError;

impl std::fmt::Display for HostOpSendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("scheduler HostOp channel closed")
    }
}

impl std::error::Error for HostOpSendError {}

/// Terminal outcome observed by the watcher which owns one supervised host
/// task's join handle.
///
/// This is distinct from an ordinary hosted-service completion. Cancellation
/// means the task disappeared without running its completion fence. Selected
/// mode carries the bounded host message for destination-owned construction;
/// default mode retains the detached compatibility reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisedHostTaskOutcome {
    /// The task panicked and the watcher retained its structured exit reason.
    Panicked {
        /// Bounded rootless payload for destination-owned reason construction.
        #[cfg(feature = "term-heap-kernel-migration")]
        message: RustPanicMessage,
        /// Detached `{rust_panic, Message}` compatibility reason.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        reason: OffHeapTerm,
    },
    /// The task was cancelled without producing an orderly completion fence.
    Cancelled,
}

/// Lifecycle authority carried by one supervised host task watcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisedHostTaskRole {
    /// The primary drive task is the producer of an orderly completion fence.
    TerminalProducer,
    /// An auxiliary reply or blocking task cannot prove that producer is gone.
    Auxiliary,
}

impl HostOpSender {
    /// Pair the trusted host-effect channel with its scheduler wake signal.
    ///
    /// # Panics
    ///
    /// Panics when `reply_scope` and `live_node` do not identify the same
    /// VM (`reply_scope.belongs_to(live_node.domain())` is `false`). Both
    /// types are `#[doc(hidden)]` runtime-wiring plumbing that a scheduler
    /// derives from its own identity (see
    /// `ProcessKernel::host_op_sender`); the two arguments should always
    /// come from the same VM's fields, never mixed across VMs.
    pub fn new(
        tx: std::sync::mpsc::Sender<HostOp>,
        notify: std::sync::Arc<tokio::sync::Notify>,
        reply_scope: ReplyScope,
        live_node: LiveNodeIdentity,
    ) -> Self {
        assert!(
            reply_scope.belongs_to(live_node.domain()),
            "host live-node and reply capabilities must share one VM identity"
        );
        Self {
            tx,
            notify: Some(notify),
            reply_scope,
            live_node,
            pid_directory: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            ingress_gate: None,
        }
    }

    /// Wrap a channel and explicit VM domain for a synchronous driver that
    /// never parks.
    ///
    /// Background schedulers must use [`Self::new`] so work queued after an
    /// idle transition cannot wait for a polling backstop.
    #[doc(hidden)]
    pub fn without_wake_in_domain(
        tx: std::sync::mpsc::Sender<HostOp>,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        Self {
            tx,
            notify: None,
            reply_scope: ReplyScope::from_domain(identity_domain.clone()),
            live_node: LiveNodeIdentity::from_domain(identity_domain),
            pid_directory: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            ingress_gate: None,
        }
    }

    /// Bind this sender to the scheduler's one shutdown admission fence.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    #[must_use]
    pub fn with_selected_ingress_gate(mut self, ingress_gate: SelectedIngressGate) -> Self {
        self.ingress_gate = Some(ingress_gate);
        self
    }

    /// Bind process-creating host operations to the VM's joined PID directory.
    #[doc(hidden)]
    #[must_use]
    pub fn with_pid_directory(mut self, pid_directory: std::sync::Arc<PidDirectory>) -> Self {
        assert!(
            pid_directory.belongs_to_vm(self.identity_domain()),
            "a host effect sender and PID directory must share one VM identity"
        );
        self.pid_directory = Some(pid_directory);
        self
    }

    pub(crate) fn pid_directory_handle(&self) -> Option<std::sync::Arc<PidDirectory>> {
        self.pid_directory.as_ref().map(std::sync::Arc::clone)
    }

    /// The VM identity used to bind process-home reply capabilities.
    #[doc(hidden)]
    pub fn reply_scope(&self) -> &ReplyScope {
        &self.reply_scope
    }

    /// The VM's live public node identity.
    #[doc(hidden)]
    pub fn live_node(&self) -> NodeName {
        self.live_node.name()
    }

    /// Borrow the VM identity which owns effects sent through this lane.
    #[doc(hidden)]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        self.live_node.domain()
    }

    /// Queue one effect and wake the scheduler when the queue accepted it.
    ///
    /// # Errors
    ///
    /// Returns [`HostOpSendError`] when the scheduler has dropped the receiver.
    pub fn send(&self, op: HostOp) -> Result<(), HostOpSendError> {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            self.send_recovering(op).map_err(|_| HostOpSendError)?;
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.tx.send(op).map_err(|_| HostOpSendError)?;
        if let Some(notify) = &self.notify {
            notify.notify_one();
        }
        Ok(())
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn send_recover(&self, op: HostOp) -> Result<(), SelectedHostOpRejected> {
        if let Some(gate) = &self.ingress_gate {
            let mut pending = Some(op);
            let accepted = gate
                .with_open(|| {
                    match self
                        .tx
                        .send(pending.take().expect("one guarded HostOp publication"))
                    {
                        Ok(()) => true,
                        Err(failure) => {
                            pending = Some(failure.0);
                            false
                        }
                    }
                })
                .unwrap_or_default();
            if !accepted {
                return Err(SelectedHostOpRejected::new(
                    pending
                        .take()
                        .expect("a rejected guarded enqueue preserves its exact HostOp"),
                ));
            }
        } else {
            self.tx
                .send(op)
                .map_err(|failure| SelectedHostOpRejected::new(failure.0))?;
        }
        if let Some(notify) = &self.notify {
            notify.notify_one();
        }
        Ok(())
    }

    /// Queue one operation through the shutdown fence and return it unchanged
    /// when the lane is sealed or disconnected.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn send_recovering(&self, op: HostOp) -> Result<(), SelectedHostOpRejected> {
        self.send_recover(op)
    }

    /// Queue one move-only semantic send for the subject's exact current
    /// resident generation, returning the source unchanged on rejection.
    ///
    /// # Errors
    ///
    /// Returns the exact source when the subject has no current generation or
    /// scheduler ingress is closed.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_host_source(
        &self,
        subject: Pid,
        dest: SendDest,
        source: SelectedHostSendSource,
    ) -> Result<(), SelectedHostSendSource> {
        let Some(directory) = self.pid_directory_handle() else {
            return Err(source);
        };
        let Some(generation) = directory.directory_generation(&subject) else {
            return Err(source);
        };
        let wrapped = HostOp::Resident {
            subject,
            generation,
            op: ResidentHostOp::SendSource { dest, source },
        };
        self.send_recover(wrapped).map_err(|rejected| {
            let rejected = rejected.into_op();
            let HostOp::Resident {
                op: ResidentHostOp::SendSource { source, .. },
                ..
            } = rejected
            else {
                unreachable!("the selected host send lane returns its exact source")
            };
            source
        })
    }

    /// Queue one move-only native-timer payload for scheduler-local
    /// preparation under the subject's exact current generation.
    ///
    /// # Errors
    ///
    /// Returns the exact source when the subject has no current generation or
    /// scheduler ingress is closed. Any acknowledgement receives the matching
    /// process-gone or VM-stopped outcome.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[allow(clippy::too_many_arguments)]
    pub fn send_selected_native_timer_source(
        &self,
        subject: Pid,
        ref_: Ref,
        destination: SelectedNativeTimerDestination,
        after_ms: u64,
        source: SelectedHostSendSource,
        wrapped: bool,
        deferred: bool,
        ack: Option<ProcessEffectAck>,
    ) -> Result<(), SelectedHostSendSource> {
        let Some(directory) = self.pid_directory_handle() else {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return Err(source);
        };
        let Some(generation) = directory.directory_generation(&subject) else {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return Err(source);
        };
        let wrapped_op = HostOp::Resident {
            subject,
            generation,
            op: ResidentHostOp::ArmNativeTimerSource {
                ref_,
                destination,
                after_ms,
                source,
                wrapped,
                deferred,
                ack,
            },
        };
        self.send_recover(wrapped_op).map_err(|rejected| {
            let rejected = rejected.into_op();
            let HostOp::Resident {
                op: ResidentHostOp::ArmNativeTimerSource { source, ack, .. },
                ..
            } = rejected
            else {
                unreachable!("the selected native timer lane returns its exact source")
            };
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::VmStopped));
            }
            source
        })
    }

    /// Queue one deferred timer commit for the subject's exact generation.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_native_timer_commit(
        &self,
        subject: Pid,
        ref_: Ref,
    ) -> Result<(), HostOpSendError> {
        let directory = self.pid_directory_handle().ok_or(HostOpSendError)?;
        let generation = directory
            .directory_generation(&subject)
            .ok_or(HostOpSendError)?;
        self.send_recover(HostOp::Resident {
            subject,
            generation,
            op: ResidentHostOp::CommitNativeTimer { ref_ },
        })
        .map_err(|rejected| {
            drop(rejected.into_op());
            HostOpSendError
        })
    }

    /// Queue one generation-bound native timer read or cancellation.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_native_timer_access(
        &self,
        subject: Pid,
        ref_: Ref,
        cancel: bool,
        ack: Option<ProcessEffectAck>,
    ) -> Result<(), HostOpSendError> {
        let Some(directory) = self.pid_directory_handle() else {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return Err(HostOpSendError);
        };
        let Some(generation) = directory.directory_generation(&subject) else {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return Err(HostOpSendError);
        };
        let op = if cancel {
            ResidentHostOp::CancelNativeTimer { ref_, ack }
        } else {
            ResidentHostOp::ReadNativeTimer {
                ref_,
                ack: ack.expect("a selected timer read owns one acknowledgement"),
            }
        };
        self.send_recover(HostOp::Resident {
            subject,
            generation,
            op,
        })
        .map_err(|rejected| {
            let HostOp::Resident { op, .. } = rejected.into_op() else {
                unreachable!("the selected timer access lane returns its resident wrapper")
            };
            match op {
                ResidentHostOp::CancelNativeTimer { ack, .. } => {
                    if let Some(ack) = ack {
                        ack.complete(Err(ProcessEffectError::VmStopped));
                    }
                }
                ResidentHostOp::ReadNativeTimer { ack, .. } => {
                    ack.complete(Err(ProcessEffectError::VmStopped));
                }
                _ => unreachable!("the selected timer access lane returns its exact operation"),
            }
            HostOpSendError
        })
    }

    /// Queue one rootless native-process terminal for the subject's exact
    /// current resident generation, returning the source unchanged when the
    /// generation is stale or scheduler ingress is closed.
    ///
    /// # Errors
    ///
    /// Returns the exact terminal source when the subject has no current
    /// generation or scheduler ingress is closed.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_native_exit_source(
        &self,
        subject: Pid,
        source: SelectedNativeExitSource,
    ) -> Result<(), SelectedNativeExitSource> {
        let Some(directory) = self.pid_directory_handle() else {
            return Err(source);
        };
        let Some(generation) = directory.directory_generation(&subject) else {
            return Err(source);
        };
        let wrapped = HostOp::Resident {
            subject,
            generation,
            op: ResidentHostOp::TerminateSelfSource {
                envelope: SelectedNativeExitEnvelope(source),
            },
        };
        self.send_recover(wrapped).map_err(|rejected| {
            let rejected = rejected.into_op();
            let HostOp::Resident {
                op: ResidentHostOp::TerminateSelfSource { envelope },
                ..
            } = rejected
            else {
                unreachable!("the selected native exit lane returns its exact source")
            };
            envelope.into_source()
        })
    }

    /// Queue one move-only semantic reply for the subject's exact current
    /// resident generation, returning both target and source on rejection.
    ///
    /// # Errors
    ///
    /// Returns the exact target and source when the subject has no current
    /// generation or scheduler ingress is closed.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_reply_source(
        &self,
        subject: Pid,
        target: ReplyTarget,
        source: SelectedNodeReplySource,
    ) -> Result<(), (ReplyTarget, SelectedNodeReplySource)> {
        let Some(directory) = self.pid_directory_handle() else {
            return Err((target, source));
        };
        let Some(generation) = directory.directory_generation(&subject) else {
            return Err((target, source));
        };
        let wrapped = HostOp::Resident {
            subject,
            generation,
            op: ResidentHostOp::ReplySource { target, source },
        };
        self.send_recover(wrapped).map_err(|rejected| {
            let rejected = rejected.into_op();
            let HostOp::Resident {
                op: ResidentHostOp::ReplySource { target, source },
                ..
            } = rejected
            else {
                unreachable!("the selected host reply lane returns its exact source")
            };
            (target, source)
        })
    }

    /// Queue one move-only direct-exit reason for the subject's exact current
    /// resident generation, returning the source unchanged on rejection.
    ///
    /// # Errors
    ///
    /// Returns the exact source when the subject has no current generation or
    /// scheduler ingress is closed. Any acknowledgement receives the matching
    /// process-gone or VM-stopped outcome.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_exit_source(
        &self,
        subject: Pid,
        to: Pid,
        source: SelectedHostSendSource,
        ack: Option<ProcessEffectAck>,
    ) -> Result<(), SelectedHostSendSource> {
        let Some(directory) = self.pid_directory_handle() else {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return Err(source);
        };
        let Some(generation) = directory.directory_generation(&subject) else {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return Err(source);
        };
        let wrapped = HostOp::Resident {
            subject,
            generation,
            op: ResidentHostOp::ExitSource { to, source, ack },
        };
        self.send_recover(wrapped).map_err(|rejected| {
            let rejected = rejected.into_op();
            let HostOp::Resident {
                op: ResidentHostOp::ExitSource { source, ack, .. },
                ..
            } = rejected
            else {
                unreachable!("the selected host exit lane returns its exact source")
            };
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::VmStopped));
            }
            source
        })
    }

    /// Queue one move-only hosted-exit source for the subject's exact current
    /// resident generation.
    ///
    /// # Errors
    ///
    /// Returns the exact source when the subject has no current generation or
    /// scheduler ingress is closed. Any acknowledgement is rejected.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_hosted_exit_source(
        &self,
        subject: Pid,
        source: SelectedHostedExitSource,
        ack: Option<SelectedHostedExitAck>,
    ) -> Result<(), SelectedHostedExitSource> {
        let Some(directory) = self.pid_directory_handle() else {
            if let Some(ack) = &ack {
                ack.complete(SelectedHostedExitBuildOutcome::Rejected);
            }
            return Err(source);
        };
        let Some(generation) = directory.directory_generation(&subject) else {
            if let Some(ack) = &ack {
                ack.complete(SelectedHostedExitBuildOutcome::Rejected);
            }
            return Err(source);
        };
        let wrapped = HostOp::Resident {
            subject,
            generation,
            op: ResidentHostOp::BeginHostedExitSource { source, ack },
        };
        self.send_recover(wrapped).map_err(|rejected| {
            let rejected = rejected.into_op();
            let HostOp::Resident {
                op: ResidentHostOp::BeginHostedExitSource { source, ack },
                ..
            } = rejected
            else {
                unreachable!("the selected hosted-exit lane returns its exact source")
            };
            if let Some(ack) = ack {
                ack.complete(SelectedHostedExitBuildOutcome::Rejected);
            }
            source
        })
    }
}

/// Scheduler acknowledgement for ordered, applied external-ingress work.
///
/// In a wired scheduler set, the marker visits every scheduler until the whole
/// set completes a round without routing more sibling work. This closes the
/// case where one scheduler appears idle just before an exit, monitor, or
/// migration consequence reaches it. A single-scheduler runtime completes the
/// same contract without a distributed round.
///
/// The fence orders only work ahead of its marker on the same ingress source.
/// It does not order effects submitted concurrently through another sender, and
/// future timers or independently-running host tasks do not hold it open.
///
/// Equality is identity equality: cloned handles name the same one-shot fence.
pub struct QuiescenceAck(std::sync::Arc<(std::sync::Mutex<QuiescenceState>, std::sync::Condvar)>);

/// Outcome of waiting for an applied-quiescence fence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuiescenceWaitOutcome {
    /// Every participating scheduler completed a stable applied round.
    Applied,
    /// A participating scheduler dropped its marker before completion.
    ParticipantDropped,
    /// The caller's finite wait expired while participants remained live.
    TimedOut,
}

struct QuiescenceState {
    acknowledged: bool,
    participants: Option<usize>,
    arrived: usize,
    activity_generations: Box<[u64]>,
    handles: usize,
}

impl QuiescenceAck {
    /// Create an unacknowledged fence handle.
    pub fn new() -> Self {
        Self(std::sync::Arc::new((
            std::sync::Mutex::new(QuiescenceState {
                acknowledged: false,
                participants: None,
                arrived: 0,
                activity_generations: Box::new([]),
                handles: 1,
            }),
            std::sync::Condvar::new(),
        )))
    }

    /// Wait for the scheduler set to apply work ordered before this marker.
    ///
    /// Returns `true` after a stable applied-quiescence round, or `false` if a
    /// participating scheduler drops its marker before completion.
    ///
    /// # Blocking
    ///
    /// Blocks the current thread until either outcome is known.
    ///
    /// # Panics
    ///
    /// Panics if the internal fence mutex is poisoned, i.e. another thread
    /// holding it (or waiting on the condvar with it held) panicked
    /// earlier. This method never panics while holding the lock itself.
    pub fn wait(&self) -> bool {
        let (state, wake) = &*self.0;
        let mut state = state.lock().expect("quiescence fence mutex poisoned");
        while !state.acknowledged && state.handles > 1 {
            state = wake.wait(state).expect("quiescence fence mutex poisoned");
        }
        state.acknowledged
    }

    /// Wait at most `timeout` for the scheduler set to apply prior work.
    ///
    /// This uses the fence's condition variable directly. It does not poll and
    /// does not cancel the marker when the caller's wait expires.
    ///
    /// # Panics
    ///
    /// Panics if the internal fence mutex is poisoned, i.e. another thread
    /// holding it (or waiting on the condvar with it held) panicked
    /// earlier. This method never panics while holding the lock itself.
    pub fn wait_timeout(&self, timeout: std::time::Duration) -> QuiescenceWaitOutcome {
        let (state, wake) = &*self.0;
        let state = state.lock().expect("quiescence fence mutex poisoned");
        let (state, _) = wake
            .wait_timeout_while(state, timeout, |state| {
                !state.acknowledged && state.handles > 1
            })
            .expect("quiescence fence mutex poisoned");
        if state.acknowledged {
            QuiescenceWaitOutcome::Applied
        } else if state.handles <= 1 {
            QuiescenceWaitOutcome::ParticipantDropped
        } else {
            QuiescenceWaitOutcome::TimedOut
        }
    }

    /// Whether every scheduler participating in this fence has acknowledged it.
    ///
    /// Scheduler integration tests use this non-blocking probe to hold one
    /// scheduler back deliberately. Application code should wait through the
    /// runtime synchronization surface instead.
    #[doc(hidden)]
    pub fn is_acknowledged(&self) -> bool {
        self.0
            .0
            .lock()
            .expect("quiescence fence mutex poisoned")
            .acknowledged
    }

    /// Arm the first scheduler-set round for this fence.
    ///
    /// Returns `true` only to the scheduler which armed the fence. That
    /// scheduler distributes one marker to every sibling; recipients see
    /// `false` and only retain their local marker.
    #[doc(hidden)]
    pub fn arm_with_snapshot<F>(&self, participants: usize, snapshot: F) -> bool
    where
        F: FnOnce() -> Box<[u64]>,
    {
        assert!(participants > 0, "a quiescence fence needs a scheduler");
        let mut state = self.0.0.lock().expect("quiescence fence mutex poisoned");
        if state.participants.is_some() {
            return false;
        }
        let activity_generations = snapshot();
        assert_eq!(
            activity_generations.len(),
            participants,
            "activity snapshot must have one generation per scheduler"
        );
        state.participants = Some(participants);
        state.activity_generations = activity_generations;
        true
    }

    /// Record one scheduler reaching an applied-quiescent point.
    ///
    /// Returns `true` when cross-scheduler activity changed during the round
    /// and the last arriving scheduler must distribute another round. A stable
    /// round acknowledges the fence.
    #[doc(hidden)]
    pub fn finish_round_with_snapshot<F>(&self, snapshot: F) -> bool
    where
        F: FnOnce() -> Box<[u64]>,
    {
        let (state, wake) = &*self.0;
        let mut state = state.lock().expect("quiescence fence mutex poisoned");
        if state.acknowledged {
            return false;
        }
        let participants = state
            .participants
            .expect("quiescence fence must be armed before finishing a round");
        state.arrived += 1;
        debug_assert!(state.arrived <= participants);
        if state.arrived != participants {
            return false;
        }
        // The final participant captures activity only after taking the same
        // mutex that serialized every earlier arrival. Taking this snapshot at
        // the call site allowed a would-be final scheduler to pause, let a
        // sibling route and arrive, then finish with a stale generation.
        let activity_generations = snapshot();
        assert_eq!(
            activity_generations.len(),
            participants,
            "activity snapshot must have one generation per scheduler"
        );
        if state.activity_generations != activity_generations {
            state.arrived = 0;
            state.activity_generations = activity_generations;
            return true;
        }
        state.acknowledged = true;
        wake.notify_all();
        false
    }
}

impl Clone for QuiescenceAck {
    fn clone(&self) -> Self {
        self.0
            .0
            .lock()
            .expect("quiescence fence mutex poisoned")
            .handles += 1;
        Self(std::sync::Arc::clone(&self.0))
    }
}

impl Drop for QuiescenceAck {
    fn drop(&mut self) {
        let (state, wake) = &*self.0;
        let mut state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.handles -= 1;
        wake.notify_all();
    }
}

impl Default for QuiescenceAck {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for QuiescenceAck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("QuiescenceAck")
            .field(&std::sync::Arc::as_ptr(&self.0))
            .finish()
    }
}

impl PartialEq for QuiescenceAck {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for QuiescenceAck {}

/// Result of handling a process-owned effect on the scheduler thread.
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "term-heap-kernel-migration"), derive(PartialEq, Eq))]
pub enum ProcessEffectOutcome {
    /// The effect completed without a return value.
    ///
    /// For deferred monitor and timer creation, this acknowledges preparation;
    /// the process home still has to queue the matching commit.
    Done,
    /// A selected direct exit was published.
    #[cfg(feature = "term-heap-kernel-migration")]
    ExitAccepted {
        /// Whether the accepted self-directed signal was fatal. The scheduler
        /// already owns and published the exact reason, so the native caller
        /// needs only this rootless unwind decision.
        fatal_self: bool,
    },
    /// A deferred link validated; `commit` is false when the link already
    /// existed and must be left untouched.
    LinkPrepared {
        /// Whether the process home must queue [`HostOp::CommitLink`].
        commit: bool,
    },
    /// A demonitor completed; `true` means the monitor was active.
    Demonitored(bool),
    /// A timer read or cancel completed with its remaining milliseconds.
    TimerAccess(Option<u64>),
    /// Node monitoring was armed, with the connected-node snapshot observed
    /// after subscription.
    NodeSnapshot(Vec<NodeName>),
}

/// The result of a synchronous erly substrate timer operation.
///
/// `NodeSubstrate` exposes timer arm and cancellation as synchronous methods,
/// while DREAM's timer wheels remain scheduler-owned. This value crosses the
/// acknowledgement channel after the scheduler has applied the operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubstrateTimerOutcome {
    /// The scheduler armed a timer and minted its wheel-routable reference.
    Armed(Ref),
    /// The scheduler cancelled a timer, returning its remaining milliseconds.
    Cancelled(Option<u64>),
    /// The scheduler rejected the destination before arming a timer.
    Rejected,
}

type SubstrateTimerSender = std::sync::mpsc::Sender<SubstrateTimerOutcome>;

/// Scheduler acknowledgement for a synchronous erly substrate timer call.
///
/// Equality is identity equality. Clones share the same one-shot sender, which
/// lets [`HostOp`] remain cloneable without treating a channel as a value.
pub struct SubstrateTimerAck(std::sync::Arc<std::sync::Mutex<Option<SubstrateTimerSender>>>);

impl SubstrateTimerAck {
    pub(crate) fn channel() -> (Self, std::sync::mpsc::Receiver<SubstrateTimerOutcome>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            Self(std::sync::Arc::new(std::sync::Mutex::new(Some(tx)))),
            rx,
        )
    }

    /// Complete the timer operation. Repeated completion is a no-op.
    ///
    /// # Panics
    ///
    /// Panics if the internal sender mutex is poisoned, i.e. another thread
    /// holding it panicked earlier. This method never panics while holding
    /// the lock itself.
    pub fn complete(&self, outcome: SubstrateTimerOutcome) {
        if let Some(tx) = self
            .0
            .lock()
            .expect("substrate timer acknowledgement mutex poisoned")
            .take()
        {
            let _ = tx.send(outcome);
        }
    }
}

impl Clone for SubstrateTimerAck {
    fn clone(&self) -> Self {
        Self(std::sync::Arc::clone(&self.0))
    }
}

impl std::fmt::Debug for SubstrateTimerAck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SubstrateTimerAck")
            .field(&std::sync::Arc::as_ptr(&self.0))
            .finish()
    }
}

impl PartialEq for SubstrateTimerAck {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SubstrateTimerAck {}

type ProcessEffectResult = Result<ProcessEffectOutcome, ProcessEffectError>;
type ProcessEffectSender = tokio::sync::oneshot::Sender<ProcessEffectResult>;

/// Result of building and parking one selected semantic hosted-exit reason.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum SelectedHostedExitBuildOutcome {
    /// The scheduler parked the owner-exit transaction and returned an exact
    /// shared owner for the host termination callback.
    Ready(OwnedTerm),
    /// The resident or semantic build became terminal before publication.
    Rejected,
}

#[cfg(feature = "term-heap-kernel-migration")]
type SelectedHostedExitSender = tokio::sync::oneshot::Sender<SelectedHostedExitBuildOutcome>;

/// One-shot acknowledgement for selected semantic hosted-exit construction.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedHostedExitAck(std::sync::Arc<std::sync::Mutex<SelectedHostedExitAckState>>);

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedHostedExitAckState {
    Pending(SelectedHostedExitSender),
    Delivered,
    Abandoned,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedHostedExitAck {
    pub(crate) fn channel() -> (
        Self,
        tokio::sync::oneshot::Receiver<SelectedHostedExitBuildOutcome>,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (
            Self(std::sync::Arc::new(std::sync::Mutex::new(
                SelectedHostedExitAckState::Pending(tx),
            ))),
            rx,
        )
    }

    /// Complete the semantic build.
    ///
    /// Returns `true` only when the waiting host callback accepted the
    /// outcome. A closed receiver is observable so the scheduler can consume
    /// or cancel the already-selected owner-exit transaction instead of
    /// leaving its resident holder parked indefinitely.
    ///
    /// # Panics
    ///
    /// Panics if another thread poisoned the acknowledgement mutex.
    pub fn complete(&self, outcome: SelectedHostedExitBuildOutcome) -> bool {
        let mut state = self
            .0
            .lock()
            .expect("selected hosted-exit acknowledgement mutex poisoned");
        let SelectedHostedExitAckState::Pending(_) = &*state else {
            return false;
        };
        let SelectedHostedExitAckState::Pending(tx) =
            std::mem::replace(&mut *state, SelectedHostedExitAckState::Abandoned)
        else {
            unreachable!("the selected hosted-exit acknowledgement was pending")
        };
        if tx.send(outcome).is_ok() {
            *state = SelectedHostedExitAckState::Delivered;
            true
        } else {
            false
        }
    }

    /// Whether the host callback abandoned its one-shot result.
    ///
    /// # Panics
    ///
    /// Panics if another thread poisoned the acknowledgement mutex.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        let state = self
            .0
            .lock()
            .expect("selected hosted-exit acknowledgement mutex poisoned");
        match &*state {
            SelectedHostedExitAckState::Pending(tx) => tx.is_closed(),
            SelectedHostedExitAckState::Delivered => false,
            SelectedHostedExitAckState::Abandoned => true,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Clone for SelectedHostedExitAck {
    fn clone(&self) -> Self {
        Self(std::sync::Arc::clone(&self.0))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for SelectedHostedExitAck {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_tuple("SelectedHostedExitAck")
            .field(&std::sync::Arc::as_ptr(&self.0))
            .finish()
    }
}

/// One-shot acknowledgement for a scheduler-owned process effect.
///
/// Equality is identity equality so [`HostOp`] remains cloneable and
/// comparable without pretending the one-shot sender is a value.
pub struct ProcessEffectAck(std::sync::Arc<std::sync::Mutex<Option<ProcessEffectSender>>>);

impl ProcessEffectAck {
    /// Create the scheduler-side acknowledgement and caller-side receiver.
    pub fn channel() -> (Self, tokio::sync::oneshot::Receiver<ProcessEffectResult>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (
            Self(std::sync::Arc::new(std::sync::Mutex::new(Some(tx)))),
            rx,
        )
    }

    /// Complete the process effect. Repeated completion is a no-op.
    ///
    /// # Panics
    ///
    /// Panics if the internal sender mutex is poisoned, i.e. another thread
    /// holding it panicked earlier. This method never panics while holding
    /// the lock itself.
    pub fn complete(&self, outcome: ProcessEffectResult) {
        if let Some(tx) = self
            .0
            .lock()
            .expect("process-effect acknowledgement mutex poisoned")
            .take()
        {
            let _ = tx.send(outcome);
        }
    }
}

impl Clone for ProcessEffectAck {
    fn clone(&self) -> Self {
        Self(std::sync::Arc::clone(&self.0))
    }
}

impl std::fmt::Debug for ProcessEffectAck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ProcessEffectAck")
            .field(&std::sync::Arc::as_ptr(&self.0))
            .finish()
    }
}

impl PartialEq for ProcessEffectAck {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ProcessEffectAck {}

/// The resolved target of a host-side send.
///
/// This is the resolved counterpart of
/// `erly_node_substrate::SendTarget`. The scheduler converts it back to the
/// corresponding BEAM target term and applies ordinary send routing, including
/// registered-name lookup, aliases, distribution, tracing, and cross-scheduler
/// delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendDest {
    /// A local pid.
    LocalPid(Pid),
    /// A local registered name.
    LocalName(Atom),
    /// A remote pid.
    RemotePid(Pid),
    /// A remote registered name.
    RemoteName {
        /// The remote node identity.
        node: NodeName,
        /// The registered name on that node.
        name: Atom,
    },
    /// A peer process alias (OTP 24+).
    AliasRef {
        /// The alias reference.
        alias_ref: Ref,
    },
    /// A local process or channel alias.
    ///
    /// A live process alias routes to its owner's mailbox. A channel alias (the
    /// off-VM `call`/`eval` reply route) delivers to its waiting channel and is
    /// then unregistered. An unregistered alias drops the message silently.
    ///
    /// `reply_gen_call` routes an `[alias | Ref]`-tagged reply here whenever the
    /// alias ref is local. OTP `gen:reply` does `Alias ! {Tag, Reply}`
    /// regardless of locality, so a local alias reply must not shortcut to
    /// the caller pid's mailbox: that would bypass alias deactivation and leave
    /// a late reply in the mailbox where OTP would drop it.
    LocalAliasRef {
        /// The local alias reference to route through the alias registry.
        alias_ref: Ref,
    },
}

/// Rootless local destination for one selected native-host timer.
///
/// Timer destinations deliberately exclude remote and alias routes. The
/// scheduler resolves registered names only when the timer fires, matching the
/// native process API's existing local timer contract.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectedNativeTimerDestination {
    /// Exact local process identity.
    Pid(Pid),
    /// Registered local process name.
    Name(Atom),
}

/// A typed effect a native host queues for the scheduler's process-runtime
/// drain.
///
/// State-changing `NodeSubstrate` operations produce these values. Allocation
/// stays off-thread, while authoritative reads use
/// [`SubstrateQuery`](crate::SubstrateQuery). The variants also cover public
/// process effects, off-VM calls and eval, and native callbacks into BEAM.
#[cfg_attr(
    not(feature = "term-heap-kernel-migration"),
    derive(Debug, Clone, PartialEq, Eq)
)]
#[cfg_attr(feature = "term-heap-kernel-migration", derive(Debug))]
pub enum HostOp {
    /// One generation-bound resident effect awaiting owner-side validation.
    Resident {
        /// Exact resident subject captured when the runtime was activated.
        subject: Pid,
        /// Directory generation that owns the effect authority.
        generation: DirectoryGeneration,
        /// Semantic effect whose subject cannot be supplied by the caller.
        op: ResidentHostOp,
    },

    /// Deliver a `'$gen_call'` reply to the caller.
    ///
    /// `msg` is the fully-built, already-DREAM-converted `{Mref, Reply}` wire
    /// term. Alias tags route through [`HostOp::Send`] so the alias registry or
    /// distribution path can apply its normal delivery rules. Delivery uses
    /// the ordinary send path, so cross-scheduler routing, wakeups, tracing,
    /// and dead-caller drops match a BEAM process send.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Reply {
        /// The replying host process. This is the sender in ordinary
        /// `erlang:trace/3` send events.
        from: Pid,
        /// The caller pid (`envelope.from_pid`) to enqueue into.
        to: Pid,
        /// The pre-built `{Tag, Reply}` reply term.
        msg: OffHeapTerm,
    },

    /// Fire-and-forget `send` (OTP `!`).
    ///
    /// The scheduler routes the resolved [`SendDest`] through its ordinary
    /// send path.
    ///
    /// `from` is the host's own pid. The
    /// `NodeSubstrate::send(target, message)` trait is correctly *senderless*:
    /// a host that needs the receiver to reply embeds the reply target in the
    /// payload (the io host's `{io_reply, MRef, Reply}` goes back to the pid the
    /// inbound `{io_request, From, MRef, _}` named, not to a wire `From`). But
    /// the distribution `From` field of a remote `!` frame is required by the
    /// protocol. DREAM mints the `HostOp` next to the host, where its own pid is
    /// known. The scheduler also uses `from` for sender-side tracing and
    /// sequential-trace token propagation on local sends.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Send {
        /// The host's own pid, used as the dist `From` on the remote send arms.
        from: Pid,
        /// Where the message goes.
        dest: SendDest,
        /// The already-DREAM-converted message term.
        msg: OffHeapTerm,
    },

    /// Fire-and-forget send from an off-VM [`EvalHandle`](crate::EvalHandle).
    ///
    /// Unlike [`Self::Send`], the caller is a synthetic wire identity and is
    /// deliberately not resident in the Store. Keeping this operation
    /// distinct prevents the scheduler from weakening the resident-host
    /// authority required by ordinary native process sends.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    OffVmSend {
        /// Synthetic caller retained as the distribution `From` identity.
        from: Pid,
        /// Where the message goes.
        dest: SendDest,
        /// The already-DREAM-converted message term.
        msg: OffHeapTerm,
    },

    /// Source-free selected send from an off-VM [`EvalHandle`](crate::EvalHandle).
    ///
    /// The scheduler retains this exact source at the HostOp FIFO head while
    /// it prepares and publishes one immutable destination-owned value.
    #[cfg(feature = "term-heap-kernel-migration")]
    OffVmSendSource {
        /// Synthetic caller retained as the distribution `From` identity.
        from: Pid,
        /// Where the message goes.
        dest: SendDest,
        /// Bounded semantic source prepared exactly once by the scheduler.
        source: SelectedHostSendSource,
    },

    /// Ask the VM for its live process using the most memory.
    ///
    /// The result is delivered to `requester` as `{Tag, {Pid, Bytes}}`, or
    /// `{Tag, undefined}` when the process snapshot is empty. At more than one
    /// scheduler, the receiver snapshots node-wide live pids and routes one
    /// asynchronous owner query per pid before reducing the results. A hosted
    /// callback queues the request and handles the result as an ordinary
    /// mailbox message; no scheduler thread waits for another.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    LargestProcessMemory {
        /// The hosted process that receives the result.
        requester: Pid,
        /// Caller-chosen correlation tag copied into the result tuple.
        tag: OffHeapTerm,
    },

    /// Register `pid` under `name` in the scheduler's name authority.
    ///
    /// The spawn itself (slot allocation) is a separate host-runtime concern;
    /// `HostOp::Register` carries only the authoritative name binding.
    Register {
        /// The name to bind.
        name: Atom,
        /// The pid to bind it to.
        pid: Pid,
    },

    /// Unregister `name` from the scheduler's name authority.
    Unregister {
        /// The name to release.
        name: Atom,
    },

    /// Terminate a locally-spawned process and reclaim its resident slot:
    /// unregister its name, fire EXIT to links and
    /// DOWN to monitors, free the slot. Idempotent on an unknown pid. Distinct
    /// from [`HostOp::Exit`], which only *delivers* a signal.
    ///
    /// `reason` selects the exit semantics the drain applies:
    ///
    /// - `None` -> a clean `ExitReason::Normal` teardown. This is the
    ///   trait-driven `terminate_local` path (orderly host shutdown reclaiming
    ///   the slot); a non-trapping linked peer is undisturbed.
    /// - `Some(term)` -> an abnormal exit carrying `term` as the reason (mapped
    ///   through `ExitReason::from_exit_term`, so any non-sentinel term is an
    ///   `Abnormal`). The drain's `exit_process` then propagates `{'EXIT', ..,
    ///   term}` to links and `{'DOWN', .., term}` to monitors.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    TerminateLocal {
        /// The local pid to terminate.
        pid: Pid,
        /// The exit reason: `None` for a `Normal` teardown, `Some(term)` for an
        /// abnormal exit carrying `term`.
        reason: Option<OffHeapTerm>,
    },

    /// Start an orderly exit initiated by the hosted service itself.
    ///
    /// The scheduler keeps the resident alive and marks it `Exiting`. Callback
    /// effects queued after this operation therefore run before
    /// [`Self::CompleteHostedExit`] publishes links and monitors.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    BeginHostedExit {
        /// The hosted service pid.
        pid: Pid,
        /// The exact exit reason retained for the completion operation.
        reason: OffHeapTerm,
    },

    /// Start an orderly selected hosted exit from one semantic or owned
    /// callback reason.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    BeginHostedExitSource {
        /// The hosted service pid.
        pid: Pid,
        /// Exact reason source retained until owner-exit preparation.
        source: SelectedHostedExitSource,
        /// Optional semantic-build acknowledgement for a callback which needs
        /// the exact built owner.
        ack: Option<SelectedHostedExitAck>,
    },

    /// Finish an orderly hosted-service exit.
    ///
    /// The drive task queues this only after `terminate` returns. Because it
    /// uses the same FIFO lane as callback sends and timer operations, the
    /// scheduler applies those cleanup effects before removing the process and
    /// publishing `EXIT` and `DOWN`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    CompleteHostedExit {
        /// The hosted service pid.
        pid: Pid,
        /// The exact reason used for link and monitor propagation.
        reason: OffHeapTerm,
    },

    /// Finish an orderly selected hosted-service exit whose complete prepared
    /// transaction remains parked in the scheduler-owned resident body.
    ///
    /// The callback task already consumed its distinct move-only reason role.
    /// This rootless fence therefore carries no duplicate term and only orders
    /// callback effects before scheduler cleanup and physical close.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    CompleteHostedExitOwned {
        /// The hosted service pid.
        pid: Pid,
    },

    /// Lowered terminal outcome from an exact generation-bound supervised
    /// host task.
    ///
    /// Production watchers emit [`ResidentHostOp::SupervisedHostTaskStopped`].
    /// The scheduler constructs this subject-bearing form only after validating
    /// that operation's resident envelope.
    #[doc(hidden)]
    SupervisedHostTaskStopped {
        /// Exact hosted service PID validated by the resident envelope.
        pid: Pid,
        /// Whether the stopped task owned the terminal completion producer.
        role: SupervisedHostTaskRole,
        /// Watcher-observed task outcome.
        outcome: SupervisedHostTaskOutcome,
    },

    /// Establish a monitor from `from` to `target`, recorded under `ref_`.
    ///
    /// The host mints `ref_` before queueing this operation. Synchronous hosts
    /// publish the table-side bookkeeping directly. Async process homes first
    /// validate with `deferred`, then publish through [`Self::CommitMonitor`]
    /// as they return the handle. A remote target routes onto the distribution
    /// monitor path in the drain. If no carrier exists, an acknowledged public
    /// process-home operation returns `RemoteUnsupported`; the push-only
    /// substrate form has already returned `ref_`, so the drain instead sends
    /// that process an immediate `DOWN(noconnection)`.
    Monitor {
        /// The monitoring process.
        from: Pid,
        /// The monitored target (pid or local name).
        target: MonitorTarget,
        /// The monitor ref the Tx already returned to the host.
        ref_: Ref,
        /// Validate without publishing until [`Self::CommitMonitor`].
        deferred: bool,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Publish a validated deferred monitor.
    ///
    /// Async process homes queue this immediately before returning the monitor
    /// handle. A dropped acknowledgement future never queues the commit, so a
    /// dead target cannot leave an unowned monitor or `DOWN` behind.
    CommitMonitor {
        /// The monitoring process.
        from: Pid,
        /// The monitored target.
        target: MonitorTarget,
        /// Reference returned by the completing async operation.
        ref_: Ref,
    },

    /// Remove a monitor (`from`'s monitor identified by `ref_`).
    Demonitor {
        /// The process that holds the monitor.
        from: Pid,
        /// The monitor ref to drop.
        ref_: Ref,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Establish a link from `from` to `to`.
    ///
    /// Async process homes validate with `deferred`, then publish through
    /// [`Self::CommitLink`] immediately before returning success.
    Link {
        /// One end of the link.
        from: Pid,
        /// The other end (local or remote pid).
        to: Pid,
        /// Validate without publishing until [`Self::CommitLink`].
        deferred: bool,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Publish a validated deferred link.
    ///
    /// If the target exits after validation, commit follows the ordinary link
    /// race: the source observes a link-exit rather than a second typed error.
    CommitLink {
        /// The linking process.
        from: Pid,
        /// The process being linked.
        to: Pid,
    },

    /// Remove a link from `from` to `to`.
    Unlink {
        /// One end of the link.
        from: Pid,
        /// The other end (local or remote pid).
        to: Pid,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Subscribe a native process to typed node-up and node-down deliveries.
    MonitorNodes {
        /// The subscribing process.
        subscriber: Pid,
        /// Result channel carrying the subscribe-then-snapshot view.
        ack: ProcessEffectAck,
    },

    /// Subscribe a native process to typed OS-signal deliveries.
    TrapSignal {
        /// The subscribing process.
        subscriber: Pid,
        /// The host signal to route to the process.
        signal: Sig,
        /// Result channel completed after the subscription is recorded.
        ack: ProcessEffectAck,
    },

    /// Deliver an exit signal to `to` with `reason` (the `Signal::Exit` path).
    ///
    /// Distinct from [`HostOp::TerminateLocal`]: this *sends* a signal (which a
    /// trap_exit process may catch); it does not unconditionally reclaim a
    /// slot.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Exit {
        /// The process sending the exit signal.
        from: Pid,
        /// The pid to signal.
        to: Pid,
        /// The exit reason term (already DREAM-converted).
        reason: OffHeapTerm,
        /// Optional result channel for a public process-home call.
        ///
        /// Internal hosts retain fire-and-forget `exit/2` semantics with
        /// `None`. Process homes use an acknowledgement so they can distinguish
        /// accepted local or distributed delivery from VM shutdown and a
        /// runtime without distribution support.
        ack: Option<ProcessEffectAck>,
    },

    /// Reply to an inbound `SPAWN_REQUEST` (erpc), routed onto the scheduler's
    /// pending distributed spawn-reply queue.
    SpawnReply {
        /// The distribution connection that carried the request.
        ///
        /// This is transport authority, independent of the semantic requester
        /// pid. Replies must return on this peer even when the request names a
        /// pid from another node.
        peer_node: NodeName,
        /// The request ref the reply correlates to.
        request_ref: Ref,
        /// The pid that issued the `spawn_request`: OTP's
        /// `{DOP_SPAWN_REPLY, Ref, To, Flags, From}` `To`. The reply must route
        /// back to this pid's node, and it names the requester whose
        /// `receive {spawn_reply, Ref, ...}` is parked. It is not recoverable
        /// from `request_ref` alone, so
        /// `NodeSubstrate::reply_spawn_request` carries it explicitly.
        requester: Pid,
        /// The accept/refuse response.
        response: SpawnReplyResponse,
    },

    /// Evaluate `catch module:function(args)` on the VM and re-deliver the
    /// outcome to `device_pid` as `{'$file_io_apply_result', token, Result}`
    /// through the native file device's `get_until` VM-apply trampoline.
    ///
    /// The native `file_io_server` device drives `io_lib:get_until` over each
    /// read chunk, applying a user-supplied tokenizer (`erl_scan:tokens`) until
    /// it returns `{stop, Result, Buf}`. That apply is loaded bytecode, so it
    /// cannot be special-cased in Rust; the sans-io device yields it here
    /// (erly `NodeSubstrate::request_apply`) and the VM evaluates it.
    ///
    /// The drain spawns a transient BEAM process that enters `function(args)`
    /// against `module`, registers a one-shot apply-result route keyed on the
    /// transient pid, and lets it run as an ordinary scheduled process. When it
    /// exits, the scheduler routes its captured outcome (the return value, or
    /// `{'EXIT', Reason}` if it raised) into `device_pid`'s mailbox. The
    /// `FileDeviceDriver` then resumes the suspended request. One apply is
    /// outstanding per device.
    ApplyMfa {
        /// The device pid awaiting the apply-result.
        device_pid: Pid,
        /// The `get_until` token correlating the result to the suspended request.
        token: u64,
        /// The tokenizer module (e.g. `io_lib`).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        module: Atom,
        /// The tokenizer function (e.g. `get_until`).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        function: Atom,
        /// The apply args (`[S, Data1, Enc, Xtra]`), already DREAM-converted.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        args: Vec<OffHeapTerm>,
        /// Rootless target and ordered semantic arguments prepared before
        /// selected ingress.
        #[cfg(feature = "term-heap-kernel-migration")]
        source: crate::SelectedApplyMfaSource,
    },

    /// Evaluate `catch module:function(args)` on the VM and hand the outcome
    /// back to a native caller (a rustls TLS hook, the dist coordinator, a
    /// socket op) via a one-shot channel keyed on `token`, rather than into a
    /// device pid's mailbox (contrast the file-device path in
    /// [`HostOp::ApplyMfa`]).
    ///
    /// This is the native-callback-into-BEAM primitive. A Rust native operation
    /// mid-flight needs the result of applying an Erlang fun/MFA (e.g. a custom
    /// `epmd_module:register_node/3`, a TLS `sni_fun`, a socket `select`
    /// resolver). That apply is arbitrary loaded bytecode, so it cannot be
    /// special-cased in Rust; the native site yields it here. The caller
    /// deposits a `oneshot::Sender` under `token` in the scheduler's
    /// native-apply registry before pushing this op; the drain spawns the same
    /// transient applier `HostOp::ApplyMfa` uses, records a native result route,
    /// and on the applier's exit sends the ETF-encoded outcome (the return
    /// value, or `{'EXIT', Reason}` on a raise, following OTP `catch`
    /// semantics) down the channel. The native caller awaits the receiver away
    /// from the scheduler thread, so no scheduler thread blocks.
    ///
    /// The move-only one-shot sender is not carried in `HostOp`; `token` is the
    /// common indirection to the deposited sender. The default runtime also
    /// keeps its `HostOp` carrier `Clone + Eq`.
    ApplyMfaNative {
        /// Correlates to the `oneshot::Sender` the caller deposited in the
        /// scheduler's native-apply registry.
        token: u64,
        /// The module to apply.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        module: Atom,
        /// The function to apply.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        function: Atom,
        /// The apply args, already DREAM-converted.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        args: Vec<OffHeapTerm>,
        /// Rootless target and ordered semantic arguments prepared before
        /// selected ingress.
        #[cfg(feature = "term-heap-kernel-migration")]
        source: crate::SelectedApplyMfaSource,
    },

    /// Apply an Erlang closure value (not an `M:F`) on the VM and hand the
    /// outcome back to a native caller via a one-shot channel keyed on `token`.
    ///
    /// The fun sibling of [`HostOp::ApplyMfaNative`]. Callers whose callback is
    /// a `fun`, not an MFA (a TLS `sni_fun((ServerName)) ->
    /// SslOpts`, a `verify_fun` per-certificate hook), cannot express their
    /// target as a module/function pair. They carry the closure itself.
    ///
    /// `fun` is a DREAM closure term (the handle decodes it from the ETF the
    /// native currency speaks; a live closure encoded via `dream_to_etf` on the
    /// consumer side round-trips to a wire-decoded `NEW_FUN_EXT` closure here).
    /// The drain resolves that wire-decoded closure to its loaded lambda
    /// (`resolve_wire_decoded_local_fun`, the same fixup the interpreter's own
    /// `apply/2` / `apply_fun` paths use), then spawns the same transient applier
    /// [`HostOp::ApplyMfaNative`] uses; only the entry differs: it enters the
    /// closure body (`fun_label`, args then captured env in the registers)
    /// rather than an exported `M:F`. On the applier's exit the ETF-encoded
    /// outcome (the return value, or `{'EXIT', Reason}` on a raise, following
    /// OTP `catch`) is sent down the channel. The default runtime reports
    /// `{'EXIT', undef}` when the closure cannot be resolved to loaded code.
    /// The selected runtime closes the receiver until its separate unresolved
    /// fun lifecycle cut lands.
    ///
    /// As with [`HostOp::ApplyMfaNative`], the one-shot sender is handed off
    /// out-of-band under `token` (a sender is neither `Clone` nor `Eq`).
    ApplyFunNative {
        /// Correlates to the `oneshot::Sender` the caller deposited in the
        /// scheduler's native-apply registry.
        token: u64,
        /// The closure to apply (a DREAM fun term).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fun: OffHeapTerm,
        /// The args to apply the closure to, already DREAM-converted.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        args: Vec<OffHeapTerm>,
        /// Rootless target and semantic values prepared before selected ingress.
        #[cfg(feature = "term-heap-kernel-migration")]
        source: crate::SelectedNativeApplyFunSource,
    },

    /// Arm a Rust process-home timer under a caller-minted reference.
    ///
    /// Blocking process homes acknowledge the scheduler arm before returning
    /// `ref_`. Async homes prepare the validated timer off-wheel, then queue
    /// [`Self::CommitNativeTimer`] immediately before returning it. `wrapped`
    /// selects `{timeout, Ref, Msg}` or the bare message. The synchronous erly
    /// substrate contract uses [`Self::ArmSubstrateTimer`] because its
    /// scheduler must mint the ref.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    ArmNativeTimer {
        /// The host-minted timer ref the wheel is keyed by (the ref the host
        /// already returned to its caller, so [`Self::CancelNativeTimer`] by the
        /// same ref matches).
        ref_: Ref,
        /// The local pid or registered name that receives the fired message.
        dest: OffHeapTerm,
        /// Milliseconds until the timer fires.
        after_ms: u64,
        /// The already-DREAM-converted message term.
        msg: OffHeapTerm,
        /// `true` -> `{timeout, Ref, Msg}`; `false` -> bare `Msg`.
        wrapped: bool,
        /// Hold the validated timer off-wheel until [`Self::CommitNativeTimer`].
        deferred: bool,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Publish a validated deferred timer to its scheduler-owned wheel.
    ///
    /// The async arm future queues this immediately before returning the timer
    /// ref. Its cancel-on-drop guard queues [`Self::CancelNativeTimer`] at every
    /// earlier cancellation point, so an abandoned arm never reaches the wheel.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    CommitNativeTimer {
        /// Reference identifying the scheduler-owned prepared timer.
        ref_: Ref,
    },

    /// Arm an erly `NodeSubstrate` timer on `owner`'s scheduler.
    ///
    /// The owning scheduler mints the reference only after accepting the arm,
    /// so multi-scheduler refs identify the wheel that holds the timer. `dest`
    /// may belong to a different scheduler; expiry uses ordinary routed
    /// message delivery.
    ArmSubstrateTimer {
        /// Process whose scheduler owns the timer wheel entry.
        owner: Pid,
        /// Local pid that receives the fired message.
        dest: Pid,
        /// Milliseconds until the timer fires.
        after_ms: u64,
        /// Detached compatibility payload in the default runtime.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        msg: OffHeapTerm,
        /// Exact canonical payload in the selected runtime.
        #[cfg(feature = "term-heap-kernel-migration")]
        msg: OwnedTerm,
        /// `true` -> `{timeout, Ref, Msg}`; `false` -> bare `Msg`.
        wrapped: bool,
        /// Synchronous acknowledgement carrying the scheduler-minted ref.
        ack: SubstrateTimerAck,
    },

    /// Cancel the native timer keyed by `ref_` in the draining scheduler's wheel
    /// through the scheduler's timer authority.
    ///
    /// Rust process homes attach an acknowledgement and receive the scheduler's
    /// remaining-time result. The synchronous erly substrate contract uses
    /// [`Self::CancelSubstrateTimer`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    CancelNativeTimer {
        /// The timer ref to cancel (the one [`Self::ArmNativeTimer`] armed).
        ref_: Ref,
        /// Optional result channel for a public process-home call.
        ack: Option<ProcessEffectAck>,
    },

    /// Cancel an erly `NodeSubstrate` timer and return its real remaining time.
    CancelSubstrateTimer {
        /// Process that owns the timer.
        owner: Pid,
        /// Timer reference returned by [`Self::ArmSubstrateTimer`].
        ref_: Ref,
        /// Synchronous acknowledgement carrying the remaining milliseconds.
        ack: SubstrateTimerAck,
    },

    /// Read the time remaining on a native timer without cancelling it.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    ReadNativeTimer {
        /// The timer ref to inspect.
        ref_: Ref,
        /// Result channel for the public process-home call.
        ack: ProcessEffectAck,
    },

    /// Evaluate `catch module:function(args)` on a fresh, crash-isolated,
    /// BEAM-visible transient process and route the outcome back through the
    /// off-VM channel alias `alias`.
    ///
    /// This is the off-VM primitive behind the public SDK's `Node::eval`. The
    /// reply uses a channel alias rather than a device-mailbox token. The
    /// scheduler reports both returns and raises through that route, and a
    /// fresh alias allows multiple evals to remain outstanding.
    ///
    /// `alias` is the caller-minted channel-alias ref (the creation-0 `local_ref`
    /// shape, minted off-thread so the caller can also cancel by it). The
    /// [`CompletionSender`](dreamvm_process::CompletionSender) the reply is handed
    /// to cannot ride this `Clone + Eq` wire. As with
    /// [`Self::ApplyMfaNative`], the
    /// [`EvalHandle`](crate::EvalHandle) deposits it in the scheduler's eval
    /// registry keyed by `alias` before pushing this op; the drain pops it back
    /// out, registers the channel alias, and spawns the runner. The reply is
    /// `{Ref, {return, Value}}` or
    /// `{Ref, {raise, Class, Reason, Stacktrace}}`; unlike OTP `catch`, a
    /// legitimate `{'EXIT', _}` return is therefore not confused with a raise.
    Eval {
        /// The caller-minted channel-alias ref: the reply route and cancel
        /// key. Correlates to the `CompletionSender` deposited in the eval
        /// registry.
        alias: Ref,
        /// The module to apply, resolved at call time (hot-reload-aware).
        module: Atom,
        /// The function to apply.
        function: Atom,
        /// Exact argument carriers: detached VM owners by default, or
        /// Send-safe typed sources in the selected composition.
        args: EvalArgs,
    },

    /// Cancel work keyed by the channel alias `alias`.
    ///
    /// The caller owns the eval timeout: on expiry it pushes this op, and the
    /// drain unregisters the channel alias, so a late reply drops silently, and
    /// kills the runner (`exit(runner, kill)`). An abandoned eval must not run
    /// forever. OTP's `erpc` kills the runner on timeout too (`execute_call`
    /// under the `{'DOWN', ..., timeout}` arm).
    ///
    /// Calls and process waits use the same cleanup path to unregister their
    /// channel alias and monitor. The eval-runner kill is a no-op for those
    /// operations because they spawn no runner.
    CancelChannelAlias {
        /// The channel-alias ref the operation was keyed by.
        alias: Ref,
    },

    /// Off-VM `gen_call` to an existing process: register the reply channel
    /// alias, then send the
    /// `'$gen_call'` envelope to the server.
    ///
    /// `envelope` is the fully-built `{'$gen_call', {From, [alias | Ref]}, Req}`
    /// term (the OTP 24+ alias From shape). The server answers via its ordinary
    /// `gen:reply` -> the alias-tagged reply routes back through the channel alias
    /// (the `reply_gen_call` local-alias fix) to the off-VM caller. As with
    /// [`Self::Eval`], the [`CompletionSender`](dreamvm_process::CompletionSender)
    /// cannot ride this `Clone + Eq` wire, so the
    /// [`EvalHandle`](crate::EvalHandle) deposits it in the eval registry keyed by
    /// `alias` before pushing this op; the drain pops it back out. For a local
    /// destination it resolves the server, binds the channel alias as a monitor,
    /// and only then delivers the request. Reply, exit, or cancellation consumes
    /// that one route. The caller owns the timeout via
    /// [`Self::CancelChannelAlias`].
    Call {
        /// The caller-minted channel-alias ref: the reply route and cancel
        /// key (correlates to the deposited `CompletionSender`).
        alias: Ref,
        /// The synthetic off-VM caller pid used as the `HostOp::Send` origin (the
        /// envelope's inner `From` pid; the alias carries the reply route, so this
        /// pid is only the send origin, never a reply target).
        from: Pid,
        /// Where the `'$gen_call'` envelope is delivered (the resolved server).
        dest: SendDest,
        /// The fully-built `{'$gen_call', {From, [alias | Ref]}, Req}` source.
        envelope: OffVmCallSource,
    },

    /// Wait for one process to exit through a monitored channel alias.
    ///
    /// Local registration is atomic with the resident live-set check.
    /// A remote target establishes `DOP_MONITOR_P` and completes through the
    /// same channel route when `DOWN` arrives. No request message is sent.
    Wait {
        /// Caller-minted channel alias and monitor reference.
        alias: Ref,
        /// Synthetic off-VM pid placed in a remote monitor frame.
        watcher: Pid,
        /// Exact process being monitored.
        target: Pid,
    },

    /// Ordered marker on the external-ingress lane.
    ///
    /// Every scheduler reaches an applied-quiescent point, and the set repeats
    /// the round if applying earlier work routed another sibling effect. The
    /// acknowledgement therefore includes causal cross-scheduler delivery and
    /// migration already admitted ahead of this marker.
    QuiescenceFence {
        /// One-shot acknowledgement shared with the runtime boundary waiter.
        ack: QuiescenceAck,
    },
}

/// Generation-bound effects one seated resident may issue.
///
/// Every variant omits the resident subject. [`ResidentHostEffects`] fills the
/// exact seated PID and rejects the operation after that directory generation
/// stops being current. Registration and arbitrary local termination are
/// intentionally absent: child admission owns initial publication, and a
/// resident may terminate only itself.
#[cfg_attr(
    not(feature = "term-heap-kernel-migration"),
    derive(Debug, Clone, PartialEq, Eq)
)]
#[cfg_attr(feature = "term-heap-kernel-migration", derive(Debug))]
pub enum ResidentHostOp {
    /// Settle one destination-owned reply through the resident sender.
    #[cfg(feature = "term-heap-kernel-migration")]
    ReplySource {
        /// Complete pid or alias reply target.
        target: ReplyTarget,
        /// Move-only Send semantic source prepared only on the scheduler.
        source: SelectedNodeReplySource,
    },
    /// Send one bounded semantic ETF source from this exact resident.
    #[cfg(feature = "term-heap-kernel-migration")]
    SendSource {
        /// Resolved local, remote, registered, or alias destination.
        dest: SendDest,
        /// Move-only source whose lexical plan is prepared on the scheduler.
        source: SelectedHostSendSource,
    },
    /// Deliver one bounded semantic exit reason from this exact resident.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    ExitSource {
        /// Target process receiving the direct exit signal.
        to: Pid,
        /// Move-only reason source prepared by the scheduler.
        source: SelectedHostSendSource,
        /// Optional result acknowledgement.
        ack: Option<ProcessEffectAck>,
    },
    /// Arm one native timer from a move-only semantic message source.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    ArmNativeTimerSource {
        /// Host-minted timer reference.
        ref_: Ref,
        /// Rootless local delivery destination.
        destination: SelectedNativeTimerDestination,
        /// Relative delay in milliseconds.
        after_ms: u64,
        /// Move-only message source prepared by the owning scheduler.
        source: SelectedHostSendSource,
        /// Whether the fired payload is wrapped as `{timeout, Ref, Msg}`.
        wrapped: bool,
        /// Whether publication waits for a matching commit operation.
        deferred: bool,
        /// Optional native-process acknowledgement.
        ack: Option<ProcessEffectAck>,
    },
    /// Reply from the resident to one caller.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Reply {
        /// Caller PID.
        to: Pid,
        /// Detached reply envelope.
        msg: OffHeapTerm,
    },
    /// Send one detached message from the resident.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Send {
        /// Message destination.
        dest: SendDest,
        /// Detached message.
        msg: OffHeapTerm,
    },
    /// Ask for the largest live process and route the result to the resident.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    LargestProcessMemory {
        /// Caller-provided response tag.
        tag: OffHeapTerm,
    },
    /// Terminate this exact resident.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    TerminateSelf {
        /// Optional abnormal reason.
        reason: Option<OffHeapTerm>,
    },
    /// Terminate this exact selected resident from one rootless source.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    TerminateSelfSource {
        /// Move-only terminal source built under the resident's inventory.
        envelope: SelectedNativeExitEnvelope,
    },
    /// Begin this resident's orderly hosted exit.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    BeginHostedExit {
        /// Exact exit reason.
        reason: OffHeapTerm,
    },
    /// Begin this resident's selected hosted exit from an exact source.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    BeginHostedExitSource {
        /// Exact reason source.
        source: SelectedHostedExitSource,
        /// Optional semantic-build acknowledgement.
        ack: Option<SelectedHostedExitAck>,
    },
    /// Complete this resident's orderly hosted exit.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    CompleteHostedExit {
        /// Exact exit reason.
        reason: OffHeapTerm,
    },
    /// Complete a selected hosted exit whose reason owners remain parked with
    /// the resident.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    CompleteHostedExitOwned,
    /// Report that this exact resident's supervised task stopped without its
    /// ordinary completion fence.
    SupervisedHostTaskStopped {
        /// Whether the stopped task owned the terminal completion producer.
        role: SupervisedHostTaskRole,
        /// Watcher-observed task outcome.
        outcome: SupervisedHostTaskOutcome,
    },
    /// Establish a monitor owned by this resident.
    Monitor {
        /// Monitor target.
        target: MonitorTarget,
        /// Monitor reference.
        ref_: Ref,
        /// Validate before later commit.
        deferred: bool,
        /// Optional acknowledgement.
        ack: Option<ProcessEffectAck>,
    },
    /// Commit a monitor previously validated for this resident.
    CommitMonitor {
        /// Monitor target.
        target: MonitorTarget,
        /// Monitor reference.
        ref_: Ref,
    },
    /// Remove a monitor owned by this resident.
    Demonitor {
        /// Monitor reference.
        ref_: Ref,
        /// Optional acknowledgement.
        ack: Option<ProcessEffectAck>,
    },
    /// Establish a link from this resident.
    Link {
        /// Other link endpoint.
        to: Pid,
        /// Validate before later commit.
        deferred: bool,
        /// Optional acknowledgement.
        ack: Option<ProcessEffectAck>,
    },
    /// Commit a link previously validated for this resident.
    CommitLink {
        /// Other link endpoint.
        to: Pid,
    },
    /// Remove a link from this resident.
    Unlink {
        /// Other link endpoint.
        to: Pid,
        /// Optional acknowledgement.
        ack: Option<ProcessEffectAck>,
    },
    /// Subscribe this resident to node events.
    MonitorNodes {
        /// Subscription acknowledgement.
        ack: ProcessEffectAck,
    },
    /// Subscribe this resident to one OS signal.
    TrapSignal {
        /// Host signal.
        signal: Sig,
        /// Subscription acknowledgement.
        ack: ProcessEffectAck,
    },
    /// Send an exit signal from this resident.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Exit {
        /// Target PID.
        to: Pid,
        /// Exit reason.
        reason: OffHeapTerm,
        /// Optional acknowledgement.
        ack: Option<ProcessEffectAck>,
    },
    /// Apply an MFA and route its result to this resident.
    ApplyMfa {
        /// Correlation token.
        token: u64,
        /// Module atom.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        module: Atom,
        /// Function atom.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        function: Atom,
        /// Detached arguments.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        args: Vec<OffHeapTerm>,
        /// Rootless selected target and ordered semantic arguments.
        #[cfg(feature = "term-heap-kernel-migration")]
        source: crate::SelectedApplyMfaSource,
    },
    /// Arm a native timer owned by this resident.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    ArmNativeTimer {
        /// Timer reference.
        ref_: Ref,
        /// Destination term.
        dest: OffHeapTerm,
        /// Relative delay in milliseconds.
        after_ms: u64,
        /// Detached message.
        msg: OffHeapTerm,
        /// Whether to wrap the message in a timeout tuple.
        wrapped: bool,
        /// Validate before later commit.
        deferred: bool,
        /// Optional acknowledgement.
        ack: Option<ProcessEffectAck>,
    },
    /// Commit a native timer previously validated for this resident.
    CommitNativeTimer {
        /// Timer reference.
        ref_: Ref,
    },
    /// Arm a substrate timer owned by this resident.
    ArmSubstrateTimer {
        /// Destination PID.
        dest: Pid,
        /// Relative delay in milliseconds.
        after_ms: u64,
        /// Detached compatibility message.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        msg: OffHeapTerm,
        /// Exact selected message owner.
        #[cfg(feature = "term-heap-kernel-migration")]
        msg: OwnedTerm,
        /// Whether to wrap the message in a timeout tuple.
        wrapped: bool,
        /// Timer acknowledgement.
        ack: SubstrateTimerAck,
    },
    /// Cancel a native timer visible to this resident.
    CancelNativeTimer {
        /// Timer reference.
        ref_: Ref,
        /// Optional acknowledgement.
        ack: Option<ProcessEffectAck>,
    },
    /// Cancel a substrate timer owned by this resident.
    CancelSubstrateTimer {
        /// Timer reference.
        ref_: Ref,
        /// Timer acknowledgement.
        ack: SubstrateTimerAck,
    },
    /// Read a native timer visible to this resident.
    ReadNativeTimer {
        /// Timer reference.
        ref_: Ref,
        /// Result acknowledgement.
        ack: ProcessEffectAck,
    },
}

impl ResidentHostOp {
    /// Lower one already generation-validated resident operation.
    #[doc(hidden)]
    #[must_use]
    pub fn into_host_op(self, pid: Pid) -> HostOp {
        match self {
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ReplySource { source, .. } => {
                retire_selected_node_reply_source(source);
                panic!("a selected reply source must enter its RustHost send terminal")
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::SendSource { .. } => {
                panic!("a selected host send source must enter its RustHost send terminal")
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ExitSource { .. } => {
                panic!("a selected host exit source must enter its resident signal terminal")
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ArmNativeTimerSource { source, ack, .. } => {
                if let Some(ack) = ack {
                    ack.complete(Err(ProcessEffectError::EncodingUnavailable));
                }
                retire_selected_host_send_source(source);
                panic!("a selected native timer source must enter its resident timer terminal")
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::Reply { to, msg } => HostOp::Reply { from: pid, to, msg },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::Send { dest, msg } => HostOp::Send {
                from: pid,
                dest,
                msg,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::LargestProcessMemory { tag } => HostOp::LargestProcessMemory {
                requester: pid,
                tag,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::TerminateSelf { reason } => HostOp::TerminateLocal { pid, reason },
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::TerminateSelfSource { envelope } => {
                retire_selected_native_exit_source(envelope.into_source());
                panic!("a selected native exit source must enter its resident terminal")
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::BeginHostedExit { reason } => HostOp::BeginHostedExit { pid, reason },
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::BeginHostedExitSource { source, ack } => {
                HostOp::BeginHostedExitSource { pid, source, ack }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::CompleteHostedExit { reason } => HostOp::CompleteHostedExit { pid, reason },
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::CompleteHostedExitOwned => HostOp::CompleteHostedExitOwned { pid },
            Self::SupervisedHostTaskStopped { role, outcome } => {
                HostOp::SupervisedHostTaskStopped { pid, role, outcome }
            }
            Self::Monitor {
                target,
                ref_,
                deferred,
                ack,
            } => HostOp::Monitor {
                from: pid,
                target,
                ref_,
                deferred,
                ack,
            },
            Self::CommitMonitor { target, ref_ } => HostOp::CommitMonitor {
                from: pid,
                target,
                ref_,
            },
            Self::Demonitor { ref_, ack } => HostOp::Demonitor {
                from: pid,
                ref_,
                ack,
            },
            Self::Link { to, deferred, ack } => HostOp::Link {
                from: pid,
                to,
                deferred,
                ack,
            },
            Self::CommitLink { to } => HostOp::CommitLink { from: pid, to },
            Self::Unlink { to, ack } => HostOp::Unlink { from: pid, to, ack },
            Self::MonitorNodes { ack } => HostOp::MonitorNodes {
                subscriber: pid,
                ack,
            },
            Self::TrapSignal { signal, ack } => HostOp::TrapSignal {
                subscriber: pid,
                signal,
                ack,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::Exit { to, reason, ack } => HostOp::Exit {
                from: pid,
                to,
                reason,
                ack,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::ApplyMfa {
                token,
                module,
                function,
                args,
            } => HostOp::ApplyMfa {
                device_pid: pid,
                token,
                module,
                function,
                args,
            },
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ApplyMfa { token, source } => HostOp::ApplyMfa {
                device_pid: pid,
                token,
                source,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::ArmNativeTimer {
                ref_,
                dest,
                after_ms,
                msg,
                wrapped,
                deferred,
                ack,
            } => HostOp::ArmNativeTimer {
                ref_,
                dest,
                after_ms,
                msg,
                wrapped,
                deferred,
                ack,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::CommitNativeTimer { ref_ } => HostOp::CommitNativeTimer { ref_ },
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::CommitNativeTimer { .. } => {
                panic!("a selected native timer commit must enter its resident timer terminal")
            }
            Self::ArmSubstrateTimer {
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            } => HostOp::ArmSubstrateTimer {
                owner: pid,
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::CancelNativeTimer { ref_, ack } => HostOp::CancelNativeTimer { ref_, ack },
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::CancelNativeTimer { ack, .. } => {
                if let Some(ack) = ack {
                    ack.complete(Err(ProcessEffectError::EncodingUnavailable));
                }
                panic!("a selected native timer cancel must enter its resident timer terminal")
            }
            Self::CancelSubstrateTimer { ref_, ack } => HostOp::CancelSubstrateTimer {
                owner: pid,
                ref_,
                ack,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::ReadNativeTimer { ref_, ack } => HostOp::ReadNativeTimer { ref_, ack },
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ReadNativeTimer { ack, .. } => {
                ack.complete(Err(ProcessEffectError::EncodingUnavailable));
                panic!("a selected native timer read must enter its resident timer terminal")
            }
        }
    }

    /// Complete any owned acknowledgement after the subject generation dies.
    #[doc(hidden)]
    pub fn reject_process_gone(self) {
        let reject = |ack: ProcessEffectAck| {
            ack.complete(Err(ProcessEffectError::ProcessGone));
        };
        match self {
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ReplySource { source, .. } => retire_selected_node_reply_source(source),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::SendSource { source, .. } => retire_selected_host_send_source(source),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ExitSource {
                source,
                ack: Some(ack),
                ..
            } => {
                reject(ack);
                retire_selected_host_send_source(source);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ExitSource {
                source, ack: None, ..
            } => retire_selected_host_send_source(source),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ArmNativeTimerSource {
                source,
                ack: Some(ack),
                ..
            } => {
                reject(ack);
                retire_selected_host_send_source(source);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ArmNativeTimerSource {
                source, ack: None, ..
            } => retire_selected_host_send_source(source),
            Self::Monitor { ack: Some(ack), .. }
            | Self::Demonitor { ack: Some(ack), .. }
            | Self::Link { ack: Some(ack), .. }
            | Self::Unlink { ack: Some(ack), .. }
            | Self::CancelNativeTimer { ack: Some(ack), .. } => reject(ack),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::ArmNativeTimer { ack: Some(ack), .. } => reject(ack),
            Self::MonitorNodes { ack }
            | Self::TrapSignal { ack, .. }
            | Self::ReadNativeTimer { ack, .. } => reject(ack),
            Self::ArmSubstrateTimer { ack, .. } | Self::CancelSubstrateTimer { ack, .. } => {
                ack.complete(SubstrateTimerOutcome::Rejected);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::TerminateSelfSource { envelope } => {
                retire_selected_native_exit_source(envelope.into_source())
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::TerminateSelf { .. } => {}
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ApplyMfa { source, .. } => retire_selected_apply_mfa_source(source),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::ApplyMfa { .. } => {}
            Self::SupervisedHostTaskStopped { .. }
            | Self::Monitor { ack: None, .. }
            | Self::CommitMonitor { .. }
            | Self::Demonitor { ack: None, .. }
            | Self::Link { ack: None, .. }
            | Self::CommitLink { .. }
            | Self::Unlink { ack: None, .. }
            | Self::CommitNativeTimer { .. }
            | Self::CancelNativeTimer { ack: None, .. } => {}
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::ArmNativeTimer { ack: None, .. } => {}
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::Reply { .. }
            | Self::Send { .. }
            | Self::LargestProcessMemory { .. }
            | Self::Exit { .. }
            | Self::BeginHostedExit { .. }
            | Self::CompleteHostedExit { .. } => {}
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::CompleteHostedExitOwned => {}
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::BeginHostedExitSource { source, ack } => {
                if let Some(ack) = ack {
                    ack.complete(SelectedHostedExitBuildOutcome::Rejected);
                }
                retire_selected_hosted_exit_source(source);
            }
        }
    }
}

/// Cloneable, exact-generation effect authority for one seated resident.
///
/// This capability exposes no raw [`HostOp`] channel. It fills every resident
/// subject from its retained PID and checks the directory generation before
/// each enqueue, so a handle retained past PID reuse fails closed.
#[derive(Clone)]
pub struct ResidentHostEffects {
    sender: HostOpSender,
    pid: Pid,
    generation: DirectoryGeneration,
    directory: std::sync::Arc<PidDirectory>,
}

/// Exact resident operation rejected before scheduler publication.
///
/// The boxed representation keeps generic recovery errors pointer-sized. A
/// caller must consume the operation through [`Self::into_op`] and settle its
/// purpose-specific acknowledgement or semantic source.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a rejected resident operation must be recovered and settled"]
pub struct ResidentHostOpRejected(Option<Box<ResidentHostOp>>);

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentHostOpRejected {
    /// Recover the exact operation rejected before scheduler publication.
    #[must_use]
    pub fn into_op(mut self) -> ResidentHostOp {
        *self
            .0
            .take()
            .expect("one rejected resident HostOp is recovered once")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for ResidentHostOpRejected {
    fn drop(&mut self) {
        let Some(op) = self.0.take() else {
            return;
        };
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| op.reject_process_gone()))
            && let Err(replacement) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
        {
            std::mem::forget(replacement);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for ResidentHostOpRejected {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentHostOpRejected")
            .finish_non_exhaustive()
    }
}

impl ResidentHostEffects {
    /// Bind one trusted scheduler lane to its current resident generation.
    ///
    /// # Panics
    ///
    /// Panics unless `pid` names `generation` in the sender's exact VM PID
    /// directory.
    #[doc(hidden)]
    #[must_use]
    pub fn bind(sender: HostOpSender, pid: Pid, generation: DirectoryGeneration) -> Self {
        let directory = sender
            .pid_directory_handle()
            .expect("resident host effects require a joined PID directory");
        assert_eq!(
            directory.directory_generation(&pid),
            Some(generation),
            "resident host effects require the exact current PID generation"
        );
        Self {
            sender,
            pid,
            generation,
            directory,
        }
    }

    /// Bind one trusted scheduler lane to the PID's exact current directory
    /// generation.
    ///
    /// This is the narrow post-admission constructor used by supervised host
    /// task watchers. A late watcher therefore cannot act on a reincarnated
    /// compact PID.
    #[doc(hidden)]
    pub fn try_bind_current(sender: HostOpSender, pid: Pid) -> Result<Self, HostOpSendError> {
        let directory = sender.pid_directory_handle().ok_or(HostOpSendError)?;
        let generation = directory
            .directory_generation(&pid)
            .ok_or(HostOpSendError)?;
        Ok(Self {
            sender,
            pid,
            generation,
            directory,
        })
    }

    /// Borrow the exact resident PID bound into every subject position.
    #[must_use]
    pub fn pid(&self) -> &Pid {
        &self.pid
    }

    /// Borrow the VM identity used by this resident effect lane.
    #[doc(hidden)]
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        self.sender.identity_domain()
    }

    /// Borrow the VM's live node name.
    #[doc(hidden)]
    #[must_use]
    pub fn live_node(&self) -> NodeName {
        self.sender.live_node()
    }

    /// Borrow the exact reply scope for this VM.
    #[doc(hidden)]
    #[must_use]
    pub fn reply_scope(&self) -> &ReplyScope {
        self.sender.reply_scope()
    }

    /// Queue one resident-bound semantic effect.
    ///
    /// # Errors
    ///
    /// Returns [`HostOpSendError`] after the exact resident generation stops
    /// being current or the scheduler drops its receiver.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send(&self, op: ResidentHostOp) -> Result<(), HostOpSendError> {
        if self.directory.directory_generation(&self.pid) != Some(self.generation) {
            return Err(HostOpSendError);
        }
        self.sender.send(HostOp::Resident {
            subject: self.pid.clone(),
            generation: self.generation,
            op,
        })
    }

    /// Queue one selected operation, returning the complete operation in a
    /// pointer-sized recovery envelope on stale generation or closed ingress.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn send_recovering(&self, op: ResidentHostOp) -> Result<(), ResidentHostOpRejected> {
        self.send_recover(op)
    }

    /// Queue one move-only selected resident effect, returning it unchanged on
    /// a stale generation or closed scheduler lane.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn send_recover(&self, op: ResidentHostOp) -> Result<(), ResidentHostOpRejected> {
        if self.directory.directory_generation(&self.pid) != Some(self.generation) {
            return Err(ResidentHostOpRejected(Some(Box::new(op))));
        }
        let wrapped = HostOp::Resident {
            subject: self.pid.clone(),
            generation: self.generation,
            op,
        };
        self.sender.send_recover(wrapped).map_err(|rejected| {
            let rejected = rejected.into_op();
            let HostOp::Resident { op, .. } = rejected else {
                unreachable!("the resident recovery lane returns its exact wrapper")
            };
            ResidentHostOpRejected(Some(Box::new(op)))
        })
    }

    /// Queue one selected semantic send, returning its exact source on stale
    /// generation or closed scheduler ingress.
    ///
    /// # Errors
    ///
    /// Returns the exact source when this resident generation is stale or
    /// scheduler ingress is closed.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_host_source(
        &self,
        dest: SendDest,
        source: SelectedHostSendSource,
    ) -> Result<(), SelectedHostSendSource> {
        self.send_recover(ResidentHostOp::SendSource { dest, source })
            .map_err(|rejected| {
                let rejected = rejected.into_op();
                let ResidentHostOp::SendSource { source, .. } = rejected else {
                    unreachable!("the selected resident send lane returns its exact source")
                };
                source
            })
    }

    /// Queue one selected native-timer payload under this resident's exact
    /// generation, returning its source on stale or closed ingress.
    ///
    /// # Errors
    ///
    /// Returns the exact source on rejection. Any acknowledgement receives
    /// the matching process-gone or VM-stopped outcome.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[allow(clippy::too_many_arguments)]
    pub fn send_selected_native_timer_source(
        &self,
        ref_: Ref,
        destination: SelectedNativeTimerDestination,
        after_ms: u64,
        source: SelectedHostSendSource,
        wrapped: bool,
        deferred: bool,
        ack: Option<ProcessEffectAck>,
    ) -> Result<(), SelectedHostSendSource> {
        if self.directory.directory_generation(&self.pid) != Some(self.generation) {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return Err(source);
        }
        let wrapped_op = HostOp::Resident {
            subject: self.pid.clone(),
            generation: self.generation,
            op: ResidentHostOp::ArmNativeTimerSource {
                ref_,
                destination,
                after_ms,
                source,
                wrapped,
                deferred,
                ack,
            },
        };
        self.sender.send_recover(wrapped_op).map_err(|rejected| {
            let rejected = rejected.into_op();
            let HostOp::Resident {
                op: ResidentHostOp::ArmNativeTimerSource { source, ack, .. },
                ..
            } = rejected
            else {
                unreachable!("the selected resident timer lane returns its exact source")
            };
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::VmStopped));
            }
            source
        })
    }

    /// Queue one commit for a timer prepared by this exact resident.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_native_timer_commit(&self, ref_: Ref) -> Result<(), HostOpSendError> {
        if self.directory.directory_generation(&self.pid) != Some(self.generation) {
            return Err(HostOpSendError);
        }
        self.sender
            .send_recover(HostOp::Resident {
                subject: self.pid.clone(),
                generation: self.generation,
                op: ResidentHostOp::CommitNativeTimer { ref_ },
            })
            .map_err(|rejected| {
                drop(rejected.into_op());
                HostOpSendError
            })
    }

    /// Queue one read or cancellation for a timer owned by this resident.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_native_timer_access(
        &self,
        ref_: Ref,
        cancel: bool,
        ack: Option<ProcessEffectAck>,
    ) -> Result<(), HostOpSendError> {
        if self.directory.directory_generation(&self.pid) != Some(self.generation) {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return Err(HostOpSendError);
        }
        let op = if cancel {
            ResidentHostOp::CancelNativeTimer { ref_, ack }
        } else {
            ResidentHostOp::ReadNativeTimer {
                ref_,
                ack: ack.expect("a selected timer read owns one acknowledgement"),
            }
        };
        self.sender
            .send_recover(HostOp::Resident {
                subject: self.pid.clone(),
                generation: self.generation,
                op,
            })
            .map_err(|rejected| {
                let HostOp::Resident { op, .. } = rejected.into_op() else {
                    unreachable!("the selected timer access lane returns its resident wrapper")
                };
                match op {
                    ResidentHostOp::CancelNativeTimer { ack, .. } => {
                        if let Some(ack) = ack {
                            ack.complete(Err(ProcessEffectError::VmStopped));
                        }
                    }
                    ResidentHostOp::ReadNativeTimer { ack, .. } => {
                        ack.complete(Err(ProcessEffectError::VmStopped));
                    }
                    _ => {
                        unreachable!("the selected timer access lane returns its exact operation")
                    }
                }
                HostOpSendError
            })
    }

    /// Queue one rootless terminal source for this exact resident, returning
    /// it unchanged on stale generation or closed scheduler ingress.
    ///
    /// # Errors
    ///
    /// Returns the exact terminal source when this resident generation is
    /// stale or scheduler ingress is closed.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_native_exit_source(
        &self,
        source: SelectedNativeExitSource,
    ) -> Result<(), SelectedNativeExitSource> {
        self.send_recover(ResidentHostOp::TerminateSelfSource {
            envelope: SelectedNativeExitEnvelope(source),
        })
        .map_err(|rejected| {
            let rejected = rejected.into_op();
            let ResidentHostOp::TerminateSelfSource { envelope } = rejected else {
                unreachable!("the selected native exit lane returns its exact source")
            };
            envelope.into_source()
        })
    }

    /// Queue one selected direct-exit reason, returning its exact source on
    /// stale generation or closed scheduler ingress.
    ///
    /// # Errors
    ///
    /// Returns the exact source when this resident generation is stale or
    /// scheduler ingress is closed. Any acknowledgement receives the matching
    /// process-gone or VM-stopped outcome.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_exit_source(
        &self,
        to: Pid,
        source: SelectedHostSendSource,
        ack: Option<ProcessEffectAck>,
    ) -> Result<(), SelectedHostSendSource> {
        if self.directory.directory_generation(&self.pid) != Some(self.generation) {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return Err(source);
        }
        let wrapped = HostOp::Resident {
            subject: self.pid.clone(),
            generation: self.generation,
            op: ResidentHostOp::ExitSource { to, source, ack },
        };
        self.sender.send_recover(wrapped).map_err(|rejected| {
            let rejected = rejected.into_op();
            let HostOp::Resident {
                op: ResidentHostOp::ExitSource { source, ack, .. },
                ..
            } = rejected
            else {
                unreachable!("the selected resident exit lane returns its exact source")
            };
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::VmStopped));
            }
            source
        })
    }

    /// Queue one selected hosted-exit source, returning it on rejection.
    ///
    /// # Errors
    ///
    /// Returns the exact source when this resident generation is stale or
    /// scheduler ingress is closed. Any acknowledgement is rejected.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_hosted_exit_source(
        &self,
        source: SelectedHostedExitSource,
        ack: Option<SelectedHostedExitAck>,
    ) -> Result<(), SelectedHostedExitSource> {
        self.send_recover(ResidentHostOp::BeginHostedExitSource { source, ack })
            .map_err(|rejected| {
                let rejected = rejected.into_op();
                let ResidentHostOp::BeginHostedExitSource { source, ack } = rejected else {
                    unreachable!("the selected resident exit lane returns its exact source")
                };
                if let Some(ack) = ack {
                    ack.complete(SelectedHostedExitBuildOutcome::Rejected);
                }
                source
            })
    }

    pub(crate) fn send_substrate_op(&self, op: HostOp) -> Result<(), HostOpSendError> {
        let resident = &self.pid;
        let op = match op {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::Reply { from, to, msg } if &from == resident => {
                ResidentHostOp::Reply { to, msg }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::Send { from, dest, msg } if &from == resident => {
                ResidentHostOp::Send { dest, msg }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::LargestProcessMemory { requester, tag } if &requester == resident => {
                ResidentHostOp::LargestProcessMemory { tag }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::TerminateLocal { pid, reason } if &pid == resident => {
                ResidentHostOp::TerminateSelf { reason }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::BeginHostedExit { pid, reason } if &pid == resident => {
                ResidentHostOp::BeginHostedExit { reason }
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            HostOp::BeginHostedExitSource { pid, source, ack } if &pid == resident => {
                ResidentHostOp::BeginHostedExitSource { source, ack }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::CompleteHostedExit { pid, reason } if &pid == resident => {
                ResidentHostOp::CompleteHostedExit { reason }
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            HostOp::CompleteHostedExitOwned { pid } if &pid == resident => {
                ResidentHostOp::CompleteHostedExitOwned
            }
            HostOp::SupervisedHostTaskStopped { pid, role, outcome } if &pid == resident => {
                ResidentHostOp::SupervisedHostTaskStopped { role, outcome }
            }
            HostOp::Monitor {
                from,
                target,
                ref_,
                deferred,
                ack,
            } if &from == resident => ResidentHostOp::Monitor {
                target,
                ref_,
                deferred,
                ack,
            },
            HostOp::CommitMonitor { from, target, ref_ } if &from == resident => {
                ResidentHostOp::CommitMonitor { target, ref_ }
            }
            HostOp::Demonitor { from, ref_, ack } if &from == resident => {
                ResidentHostOp::Demonitor { ref_, ack }
            }
            HostOp::Link {
                from,
                to,
                deferred,
                ack,
            } if &from == resident => ResidentHostOp::Link { to, deferred, ack },
            HostOp::CommitLink { from, to } if &from == resident => {
                ResidentHostOp::CommitLink { to }
            }
            HostOp::Unlink { from, to, ack } if &from == resident => {
                ResidentHostOp::Unlink { to, ack }
            }
            HostOp::MonitorNodes { subscriber, ack } if &subscriber == resident => {
                ResidentHostOp::MonitorNodes { ack }
            }
            HostOp::TrapSignal {
                subscriber,
                signal,
                ack,
            } if &subscriber == resident => ResidentHostOp::TrapSignal { signal, ack },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::Exit {
                from,
                to,
                reason,
                ack,
            } if &from == resident => ResidentHostOp::Exit { to, reason, ack },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::ApplyMfa {
                device_pid,
                token,
                module,
                function,
                args,
            } if &device_pid == resident => ResidentHostOp::ApplyMfa {
                token,
                module,
                function,
                args,
            },
            #[cfg(feature = "term-heap-kernel-migration")]
            HostOp::ApplyMfa {
                device_pid,
                token,
                source,
            } if &device_pid == resident => ResidentHostOp::ApplyMfa { token, source },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::ArmNativeTimer {
                ref_,
                dest,
                after_ms,
                msg,
                wrapped,
                deferred,
                ack,
            } => ResidentHostOp::ArmNativeTimer {
                ref_,
                dest,
                after_ms,
                msg,
                wrapped,
                deferred,
                ack,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::CommitNativeTimer { ref_ } => ResidentHostOp::CommitNativeTimer { ref_ },
            HostOp::ArmSubstrateTimer {
                owner,
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            } if &owner == resident => ResidentHostOp::ArmSubstrateTimer {
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            },
            HostOp::CancelSubstrateTimer { owner, ref_, ack } if &owner == resident => {
                ResidentHostOp::CancelSubstrateTimer { ref_, ack }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::CancelNativeTimer { ref_, ack } => {
                ResidentHostOp::CancelNativeTimer { ref_, ack }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::ReadNativeTimer { ref_, ack } => ResidentHostOp::ReadNativeTimer { ref_, ack },
            _ => return Err(HostOpSendError),
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            self.send(op)
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            self.send_recovering(op).map_err(|rejected| {
                rejected.into_op().reject_process_gone();
                HostOpSendError
            })
        }
    }
}

/// The target of a [`HostOp::Monitor`]: a pid or a local registered name.
///
/// Mirrors `erly_symbols::MonitorTarget` (which is intentionally local-only;
/// remote named monitoring is a distribution-layer concern off the seam), kept
/// as its own enum here so the scheduler matches on a `HostOp`-local type rather
/// than reaching into `erly-symbols` at the drain site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorTarget {
    /// A pid (local or remote; the pid carries its node).
    Pid(Pid),
    /// A local registered name.
    Name(Atom),
}

/// The accept/refuse decision for a [`HostOp::SpawnReply`].
///
/// Mirrors `erly_node_substrate::SpawnResponse` in a `HostOp`-local shape (the
/// canonical identity types only, no erly-side wrapper), so the scheduler maps
/// it onto the SPAWN_REPLY dispatch DREAM already does for erpc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnReplyResponse {
    /// Accepted: here is the freshly-spawned local pid.
    Accepted {
        /// The spawned pid.
        pid: Pid,
    },
    /// Refused with this reason atom (e.g. `system_limit`, `badopt`).
    Refused {
        /// The refuse reason atom.
        reason: Atom,
    },
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "term-heap-kernel-migration")]
    use super::{
        HostOp, SelectedBoundedHostOpSender, SelectedHostedExitAck, SelectedHostedExitBuildOutcome,
        SelectedIngressGate,
    };
    use super::{ProcessEffectAck, ProcessEffectOutcome, QuiescenceAck, QuiescenceWaitOutcome};
    use std::time::Duration;

    #[cfg(feature = "term-heap-kernel-migration")]
    struct PanicOnDrop;

    #[cfg(feature = "term-heap-kernel-migration")]
    impl dreamvm_nif::Encode for PanicOnDrop {
        fn encode_selected<'build>(
            &self,
            context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
        ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
        {
            context.atom(erly_symbols::Atom::known("init_failed"))
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("init reason destructor panic")
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_native_exit_compiles_a_bounded_local_identity_reason() {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let resident = identity_domain
            .mint_pid(17, 0)
            .expect("the test domain mints one local resident");
        let reason = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("shutdown")),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Pid(resident.to_erly()),
                erly_etf::Term::Binary(b"maintenance".to_vec()),
            ]),
        ]);
        let mut source = super::SelectedNativeExitSource::from_etf(&reason, &identity_domain)
            .expect("the bounded startup reason is structurally valid")
            .into_host_send_source();

        assert!(matches!(
            source.prepare(),
            super::SelectedHostSendPreparation::Ready {
                owned,
                retirement_incident: false,
                ..
            } if owned.is_empty()
        ));
        assert!(source.retire_with_incident().is_none());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_native_exit_retirement_contains_a_typed_destructor_panic() {
        let source = super::SelectedNativeExitSource::from_typed(PanicOnDrop);
        let incident = source
            .retire_with_incident()
            .expect("typed retirement reports the contained destructor panic");
        drop(incident);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_hosted_exit_ack_distinguishes_delivery_from_abandonment() {
        let (delivered, receiver) = SelectedHostedExitAck::channel();
        assert!(!delivered.is_closed());
        assert!(delivered.complete(SelectedHostedExitBuildOutcome::Rejected));
        assert!(!delivered.is_closed());
        assert!(matches!(
            receiver.blocking_recv(),
            Ok(SelectedHostedExitBuildOutcome::Rejected)
        ));

        let (abandoned, receiver) = SelectedHostedExitAck::channel();
        drop(receiver);
        assert!(abandoned.is_closed());
        assert!(!abandoned.complete(SelectedHostedExitBuildOutcome::Rejected));
        assert!(abandoned.is_closed());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[tokio::test]
    async fn bounded_permit_acquired_before_shutdown_returns_exact_operation() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        let gate = SelectedIngressGate::new();
        let sender = SelectedBoundedHostOpSender::new(sender, gate.clone());
        let permit = sender.reserve().await.expect("the empty lane has capacity");
        gate.close();
        let ack = QuiescenceAck::new();
        let rejected = permit
            .send(HostOp::QuiescenceFence { ack: ack.clone() })
            .expect_err("a pre-shutdown permit cannot publish after sealing")
            .into_op();
        assert!(matches!(rejected, HostOp::QuiescenceFence { .. }));
        assert!(receiver.try_recv().is_err());
        assert!(matches!(
            ack.wait_timeout(Duration::ZERO),
            QuiescenceWaitOutcome::TimedOut
        ));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn blocking_bounded_send_cannot_publish_after_shutdown_drain() {
        let (raw, mut receiver) = tokio::sync::mpsc::channel(1);
        let gate = SelectedIngressGate::new();
        let sender = SelectedBoundedHostOpSender::new(raw, gate.clone());
        let first_ack = QuiescenceAck::new();
        sender
            .try_send(HostOp::QuiescenceFence {
                ack: first_ack.clone(),
            })
            .expect("the first marker fills the bounded lane");

        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(1);
        let second_ack = QuiescenceAck::new();
        let thread_ack = second_ack.clone();
        let publisher = std::thread::spawn(move || {
            started_tx.send(()).expect("the publisher announces entry");
            sender.blocking_send(HostOp::QuiescenceFence { ack: thread_ack })
        });
        started_rx
            .recv()
            .expect("the publisher entered blocking send");
        for _ in 0..32 {
            std::thread::yield_now();
        }
        gate.close();

        let rejected = publisher
            .join()
            .expect("the blocking publisher does not panic")
            .expect_err("a sealed full lane returns the waiting operation")
            .into_op();
        assert!(matches!(rejected, HostOp::QuiescenceFence { .. }));
        assert!(matches!(
            receiver.try_recv(),
            Ok(HostOp::QuiescenceFence { .. })
        ));
        assert!(receiver.try_recv().is_err());
        assert!(matches!(
            second_ack.wait_timeout(Duration::ZERO),
            QuiescenceWaitOutcome::TimedOut
        ));
    }

    #[test]
    fn quiescence_wait_reports_a_dropped_scheduler_marker() {
        let waiter = QuiescenceAck::new();
        let marker = waiter.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(waiter.wait()).unwrap());

        drop(marker);

        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)),
            Ok(false),
            "a stopped scheduler must not strand the quiescence waiter"
        );
    }

    #[test]
    fn quiescence_wait_reports_an_acknowledged_marker() {
        let waiter = QuiescenceAck::new();
        let marker = waiter.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(waiter.wait()).unwrap());

        assert!(marker.arm_with_snapshot(1, || vec![0].into_boxed_slice()));
        assert!(!marker.finish_round_with_snapshot(|| vec![0].into_boxed_slice()));

        assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Ok(true));
    }

    #[test]
    fn bounded_quiescence_wait_distinguishes_all_terminal_states() {
        let timed_out = QuiescenceAck::new();
        let held_marker = timed_out.clone();
        assert_eq!(
            timed_out.wait_timeout(Duration::from_millis(1)),
            QuiescenceWaitOutcome::TimedOut
        );
        drop(held_marker);

        let dropped = QuiescenceAck::new();
        let dropped_marker = dropped.clone();
        drop(dropped_marker);
        assert_eq!(
            dropped.wait_timeout(Duration::from_secs(1)),
            QuiescenceWaitOutcome::ParticipantDropped
        );

        let applied = QuiescenceAck::new();
        let applied_marker = applied.clone();
        assert!(applied_marker.arm_with_snapshot(1, || vec![0].into_boxed_slice()));
        assert!(!applied_marker.finish_round_with_snapshot(|| vec![0].into_boxed_slice()));
        assert_eq!(
            applied.wait_timeout(Duration::from_secs(1)),
            QuiescenceWaitOutcome::Applied
        );
    }

    #[test]
    fn quiescence_snapshots_only_when_arming_and_finishing() {
        let ack = QuiescenceAck::new();
        let snapshots = std::sync::atomic::AtomicUsize::new(0);

        assert!(ack.arm_with_snapshot(2, || {
            snapshots.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            vec![0, 0].into_boxed_slice()
        }));
        assert!(!ack.arm_with_snapshot(2, || {
            panic!("an already-armed participant must not take a snapshot")
        }));
        assert!(!ack.finish_round_with_snapshot(|| {
            panic!("a non-final participant must not take a snapshot")
        }));
        assert!(!ack.finish_round_with_snapshot(|| {
            snapshots.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            vec![0, 0].into_boxed_slice()
        }));

        assert_eq!(snapshots.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert!(ack.is_acknowledged());
    }

    #[test]
    fn quiescence_repeats_after_any_source_changes_before_final_arrival() {
        let ack = QuiescenceAck::new();
        assert!(ack.arm_with_snapshot(2, || vec![0, 0].into_boxed_slice()));

        assert!(!ack.finish_round_with_snapshot(|| {
            panic!("a non-final participant must not take a snapshot")
        }));
        assert!(ack.finish_round_with_snapshot(|| vec![0, 1].into_boxed_slice()));
        assert!(!ack.is_acknowledged());

        assert!(!ack.finish_round_with_snapshot(|| {
            panic!("a non-final participant must not take a snapshot")
        }));
        assert!(!ack.finish_round_with_snapshot(|| vec![0, 1].into_boxed_slice()));
        assert!(ack.is_acknowledged());
    }

    #[test]
    fn quiescence_final_snapshot_is_taken_under_ack_mutex() {
        let ack = QuiescenceAck::new();
        assert!(ack.arm_with_snapshot(1, || vec![0].into_boxed_slice()));

        assert!(!ack.finish_round_with_snapshot(|| {
            assert!(matches!(
                ack.0.0.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            vec![0].into_boxed_slice()
        }));
        assert!(ack.is_acknowledged());
    }

    #[test]
    fn process_effect_ack_delivers_the_scheduler_outcome() {
        let (ack, rx) = ProcessEffectAck::channel();
        ack.complete(Ok(ProcessEffectOutcome::Demonitored(true)));
        assert_eq!(
            rx.blocking_recv(),
            Ok(Ok(ProcessEffectOutcome::Demonitored(true)))
        );
    }

    #[test]
    fn dropping_a_process_effect_ack_closes_the_waiter() {
        let (ack, rx) = ProcessEffectAck::channel();
        drop(ack);
        assert!(
            rx.blocking_recv().is_err(),
            "a stopped scheduler must not strand a lifecycle caller"
        );
    }
}
