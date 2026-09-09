//! Native callbacks into BEAM.
//!
//! A native Rust operation may need an Erlang fun or MFA result while it is in
//! progress. [`NativeCallbackHandle`] queues that apply for the scheduler and
//! returns a one-shot receiver. The applied code runs as a real BEAM process;
//! the native caller waits on its own task rather than blocking the scheduler.
//!
//! Results follow `catch` semantics: a normal return yields the value, while a
//! raise yields `{'EXIT', Reason}`. Default-runtime missing or stale targets
//! arrive as `undef` exits rather than Rust-side special cases. Selected
//! unresolved-target parity remains a later target-lifecycle cut.
//!
//! The handle deposits the one-shot sender in [`NativeApplyPending`] before it
//! queues the [`HostOp`](crate::HostOp). A shared token connects the scheduler's
//! result route to that sender. The handle lives in this crate so native BIF
//! crates can use it without depending upward on `dreamvm-sched`; the scheduler
//! installs the correct handle for each running slot.

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::EtfError;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_etf::etf_to_dream_in_domain;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_etf::{
    SelectedEtfTermBuildLimits, SelectedEtfTermBuildRecipe, SelectedEtfTermBuildRecipeFailure,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use tokio::sync::oneshot;

use crate::{HostOp, HostOpSender};

/// The shared token -> one-shot-sender handoff registry backing
/// [`HostOp::ApplyMfaNative`] / [`HostOp::ApplyFunNative`].
///
/// The [`NativeCallbackHandle`] inserts a sender here before pushing the op; the
/// scheduler drain pops it back out. The move-only sender cannot be a `HostOp`
/// field, and the default runtime additionally requires its `HostOp` carrier to
/// remain `Clone + Eq`, so `token` is the common indirection. Shared `Arc` lets
/// the handle (which may run on any Tokio thread) and scheduler thread reach it.
pub type NativeApplyPending = Arc<std::sync::Mutex<HashMap<u64, NativeCallbackSender>>>;

/// Feature-independent sender retained by the scheduler for one native apply.
#[doc(hidden)]
pub struct NativeCallbackSender {
    inner: oneshot::Sender<NativeCallbackReply>,
}

impl NativeCallbackSender {
    /// Whether the native caller has stopped waiting for this result.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    /// Publish one default-runtime result.
    ///
    /// # Errors
    ///
    /// Returns the exact result when the native caller has stopped waiting.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send(self, result: EtfTerm) -> Result<(), EtfTerm> {
        self.inner
            .send(NativeCallbackReply::Term(result))
            .map_err(|reply| match reply {
                NativeCallbackReply::Term(term) => term,
            })
    }

    /// Publish one fully prepared selected-runtime result.
    ///
    /// # Errors
    ///
    /// Returns the exact prepared result when the native caller has stopped
    /// waiting.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected(
        self,
        result: SelectedNativeApplyReply,
    ) -> Result<(), SelectedNativeApplyReply> {
        self.inner
            .send(NativeCallbackReply::Selected(result))
            .map_err(|reply| match reply {
                NativeCallbackReply::Selected(result) => result,
                NativeCallbackReply::SelectedFailure(_) => {
                    unreachable!("the selected reply sender retains its exact variant")
                }
            })
    }

    /// Publish one terminal selected-runtime result failure.
    ///
    /// The scheduler calls this only after it has contained the exact encoded
    /// source. The failure therefore carries no resident or owned term.
    ///
    /// # Errors
    ///
    /// Returns the exact failure when the native caller has stopped waiting.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_selected_failure(
        self,
        error: NativeCallbackProjectionError,
    ) -> Result<(), NativeCallbackProjectionError> {
        self.inner
            .send(NativeCallbackReply::SelectedFailure(error))
            .map_err(|reply| match reply {
                NativeCallbackReply::SelectedFailure(error) => error,
                NativeCallbackReply::Selected(_) => {
                    unreachable!("the selected failure sender retains its exact variant")
                }
            })
    }
}

enum NativeCallbackReply {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Term(EtfTerm),
    #[cfg(feature = "term-heap-kernel-migration")]
    Selected(SelectedNativeApplyReply),
    #[cfg(feature = "term-heap-kernel-migration")]
    SelectedFailure(NativeCallbackProjectionError),
}

impl NativeCallbackReply {
    fn into_term(self) -> Result<EtfTerm, NativeCallbackReceiveError> {
        match self {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::Term(term) => Ok(term),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::Selected(result) => result.into_term(),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::SelectedFailure(error) => Err(NativeCallbackReceiveError::Projection(error)),
        }
    }
}

/// Failure while receiving or projecting one native callback result.
#[derive(Debug)]
pub enum NativeCallbackReceiveError {
    /// The result producer closed the one-shot without a result.
    Closed,
    /// The selected bounded result could not be encoded or projected.
    #[cfg(feature = "term-heap-kernel-migration")]
    Projection(NativeCallbackProjectionError),
}

impl std::fmt::Display for NativeCallbackReceiveError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => formatter.write_str("native callback result channel closed"),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::Projection(error) => {
                write!(formatter, "native callback projection failed: {error}")
            }
        }
    }
}

impl std::error::Error for NativeCallbackReceiveError {}

/// Nonblocking native callback receive outcome.
#[derive(Debug)]
pub enum NativeCallbackTryRecvError {
    /// No result is buffered yet.
    Empty,
    /// The result producer closed the one-shot without a result.
    Closed,
    /// The selected bounded result could not be encoded or projected.
    #[cfg(feature = "term-heap-kernel-migration")]
    Projection(NativeCallbackProjectionError),
}

impl std::fmt::Display for NativeCallbackTryRecvError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => formatter.write_str("native callback result is not ready"),
            Self::Closed => formatter.write_str("native callback result channel closed"),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::Projection(error) => {
                write!(formatter, "native callback projection failed: {error}")
            }
        }
    }
}

impl std::error::Error for NativeCallbackTryRecvError {}

/// Native callback result receiver with the same await, poll, and blocking
/// modes as Tokio's one-shot receiver.
///
/// Selected callbacks retain their immutable source while the scheduler
/// performs bounded ETF encoding. The final segmented body is projected into
/// an [`EtfTerm`] only when this receiver is consumed off the scheduler.
pub struct NativeCallbackReceiver {
    inner: oneshot::Receiver<NativeCallbackReply>,
}

impl NativeCallbackReceiver {
    /// Attempt to receive the callback result without waiting.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallbackTryRecvError::Empty`] while no reply is ready,
    /// [`NativeCallbackTryRecvError::Closed`] when the result producer closes the
    /// channel, or the selected projection failure after a reply arrives.
    pub fn try_recv(&mut self) -> Result<EtfTerm, NativeCallbackTryRecvError> {
        match self.inner.try_recv() {
            Ok(reply) => reply.into_term().map_err(|error| match error {
                NativeCallbackReceiveError::Closed => NativeCallbackTryRecvError::Closed,
                #[cfg(feature = "term-heap-kernel-migration")]
                NativeCallbackReceiveError::Projection(error) => {
                    NativeCallbackTryRecvError::Projection(error)
                }
            }),
            Err(oneshot::error::TryRecvError::Empty) => Err(NativeCallbackTryRecvError::Empty),
            Err(oneshot::error::TryRecvError::Closed) => Err(NativeCallbackTryRecvError::Closed),
        }
    }

    /// Block the calling thread until the callback completes or its sender
    /// closes.
    ///
    /// This must not run on the VM scheduler thread.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallbackReceiveError::Closed`] when the result producer closes
    /// the channel, or the selected projection failure after a reply arrives.
    pub fn blocking_recv(self) -> Result<EtfTerm, NativeCallbackReceiveError> {
        self.inner
            .blocking_recv()
            .map_err(|_| NativeCallbackReceiveError::Closed)?
            .into_term()
    }

    /// Close this receiver without dropping it.
    pub fn close(&mut self) {
        self.inner.close();
    }

    /// Whether this receiver has already yielded its terminal result.
    #[must_use]
    pub fn is_terminated(&self) -> bool {
        self.inner.is_terminated()
    }

    /// Whether no buffered callback result is currently available.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

impl Future for NativeCallbackReceiver {
    type Output = Result<EtfTerm, NativeCallbackReceiveError>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.inner).poll(context).map(|result| {
            result
                .map_err(|_| NativeCallbackReceiveError::Closed)
                .and_then(NativeCallbackReply::into_term)
        })
    }
}

/// Catch-compatible selected callback result shape.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedNativeApplyOutcome {
    /// Return the encoded source unchanged.
    Return,
    /// Wrap the encoded caught reason as `{'EXIT', Reason}`.
    CaughtExit,
}

/// Move-only selected callback result projected by [`NativeCallbackReceiver`].
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedNativeApplyReply {
    outcome: SelectedNativeApplyOutcome,
    source: Option<dreamvm_term::OwnedTerm>,
    chunks: Vec<Box<[u8]>>,
    deferred_magic: Vec<dreamvm_term::DeferredMagicReferenceSave>,
}

/// Selected result encoding or off-scheduler projection failure.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
pub enum NativeCallbackProjectionError {
    /// The bounded result cursor could not reserve persistent host work.
    EncodingCapacity(dreamvm_term::OwnedTermVisitCursorCapacityRejection),
    /// The bounded result encoder rejected the owned semantic source.
    Encoding(EtfError),
    /// The complete segmented body length overflowed `usize`.
    LengthOverflow,
    /// Explicit contiguous ETF or catch-tuple storage could not be reserved.
    BufferAllocation,
    /// The trusted bounded encoder emitted an invalid body.
    Decode(erly_etf::DecodeError),
    /// A deferred MagicRef recovery association could not be published.
    MagicReferenceSave(dreamvm_term::MagicReferenceSaveError),
    /// Projection, including ordinary decoder allocation, panicked; the panic
    /// payload and exact source were contained.
    ProjectionIncident,
    /// Exact source retirement panicked after projection.
    RetirementIncident,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl std::fmt::Display for NativeCallbackProjectionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EncodingCapacity(error) => {
                write!(formatter, "bounded ETF cursor capacity failed: {error:?}")
            }
            Self::Encoding(error) => write!(formatter, "bounded ETF encoding failed: {error}"),
            Self::LengthOverflow => formatter.write_str("segmented ETF length overflowed"),
            Self::BufferAllocation => {
                formatter.write_str("explicit ETF projection storage was rejected")
            }
            Self::Decode(error) => write!(formatter, "bounded ETF body was invalid: {error}"),
            Self::MagicReferenceSave(error) => {
                write!(formatter, "MagicRef recovery publication failed: {error}")
            }
            Self::ProjectionIncident => formatter.write_str("ETF projection panicked"),
            Self::RetirementIncident => formatter.write_str("source retirement panicked"),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl std::error::Error for NativeCallbackProjectionError {}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeApplyReply {
    /// Retain one fully encoded result and its exact source until off-scheduler
    /// projection or receiver cancellation.
    #[must_use]
    pub fn new(
        outcome: SelectedNativeApplyOutcome,
        encoded: dreamvm_etf::SelectedOwnedEtfTerm,
    ) -> Self {
        let (source, chunks, deferred_magic) = encoded.into_parts();
        Self {
            outcome,
            source: Some(source),
            chunks,
            deferred_magic,
        }
    }

    fn into_term(mut self) -> Result<EtfTerm, NativeCallbackReceiveError> {
        let projected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.project_term()
                .and_then(|value| self.project_outcome(value))
        }));
        let value = match projected {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => {
                let retirement_incident = self.retire_source_contained();
                return Err(NativeCallbackReceiveError::Projection(
                    Self::first_projection_error(Some(error), retirement_incident)
                        .expect("one projection failure remains the first failure"),
                ));
            }
            Err(incident) => {
                retire_panic_payload_contained(incident);
                let retirement_incident = self.retire_source_contained();
                return Err(NativeCallbackReceiveError::Projection(
                    Self::first_projection_error(
                        Some(NativeCallbackProjectionError::ProjectionIncident),
                        retirement_incident,
                    )
                    .expect("one projection incident remains the first failure"),
                ));
            }
        };
        let deferred_magic = std::mem::take(&mut self.deferred_magic);
        for save in deferred_magic {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| save.publish())) {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    let retirement_incident = self.retire_source_contained();
                    return Err(NativeCallbackReceiveError::Projection(
                        Self::first_projection_error(
                            Some(NativeCallbackProjectionError::MagicReferenceSave(error)),
                            retirement_incident,
                        )
                        .expect("one recovery-save failure remains the first failure"),
                    ));
                }
                Err(incident) => {
                    retire_panic_payload_contained(incident);
                    let retirement_incident = self.retire_source_contained();
                    return Err(NativeCallbackReceiveError::Projection(
                        Self::first_projection_error(
                            Some(NativeCallbackProjectionError::ProjectionIncident),
                            retirement_incident,
                        )
                        .expect("one recovery-save incident remains the first failure"),
                    ));
                }
            }
        }
        if let Some(error) = Self::first_projection_error(None, self.retire_source_contained()) {
            return Err(NativeCallbackReceiveError::Projection(error));
        }
        Ok(value)
    }

    fn first_projection_error(
        first_error: Option<NativeCallbackProjectionError>,
        retirement_incident: bool,
    ) -> Option<NativeCallbackProjectionError> {
        first_error.or_else(|| {
            retirement_incident.then_some(NativeCallbackProjectionError::RetirementIncident)
        })
    }

    fn project_term(&self) -> Result<EtfTerm, NativeCallbackProjectionError> {
        let body_len = self.chunks.iter().try_fold(0usize, |len, chunk| {
            len.checked_add(chunk.len())
                .ok_or(NativeCallbackProjectionError::LengthOverflow)
        })?;
        let total_len = body_len
            .checked_add(1)
            .ok_or(NativeCallbackProjectionError::LengthOverflow)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(total_len)
            .map_err(|_| NativeCallbackProjectionError::BufferAllocation)?;
        bytes.push(131);
        for chunk in &self.chunks {
            bytes.extend_from_slice(chunk);
        }
        erly_etf::decode_with_prefix(&bytes).map_err(NativeCallbackProjectionError::Decode)
    }

    fn project_outcome(&self, value: EtfTerm) -> Result<EtfTerm, NativeCallbackProjectionError> {
        if self.outcome == SelectedNativeApplyOutcome::Return {
            return Ok(value);
        }
        let mut fields = Vec::new();
        fields
            .try_reserve_exact(2)
            .map_err(|_| NativeCallbackProjectionError::BufferAllocation)?;
        fields.push(EtfTerm::Atom(Atom::known("EXIT")));
        fields.push(value);
        Ok(EtfTerm::Tuple(fields))
    }

    fn retire_source_contained(&mut self) -> bool {
        if let Some(source) = self.source.take()
            && let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
        {
            retire_panic_payload_contained(incident);
            return true;
        }
        false
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for SelectedNativeApplyReply {
    fn drop(&mut self) {
        let _ = self.retire_source_contained();
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_panic_payload_contained(payload: Box<dyn std::any::Any + Send + 'static>) {
    if let Err(replacement) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
    {
        std::mem::forget(replacement);
    }
}

/// Why a native callback could not be dispatched or completed.
#[derive(Debug)]
pub enum NativeCallbackError {
    /// An argument term could not be converted into a VM term.
    ArgConversion(EtfError),
    /// A selected callback value could not become a bounded semantic recipe.
    #[cfg(feature = "term-heap-kernel-migration")]
    SelectedPreparation(SelectedEtfTermBuildRecipeFailure),
    /// The scheduler's `HostOp` channel is closed (the scheduler is gone).
    SchedulerGone,
    /// A selected result could not be encoded or projected outside the
    /// scheduler.
    #[cfg(feature = "term-heap-kernel-migration")]
    ResultProjection(NativeCallbackProjectionError),
    /// The apply was dispatched but the result channel closed before a value
    /// arrived. This covers scheduler shutdown, an unencodable default-runtime
    /// outcome, and the selected runtime's current unresolved MFA or fun
    /// terminal. Selected encoding and projection failures use the selected
    /// `ResultProjection` variant instead.
    Cancelled,
}

impl std::fmt::Display for NativeCallbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ArgConversion(e) => write!(f, "native callback arg conversion failed: {e}"),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::SelectedPreparation(e) => {
                write!(f, "native callback semantic preparation failed: {e}")
            }
            Self::SchedulerGone => write!(f, "native callback scheduler channel closed"),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ResultProjection(error) => {
                write!(f, "native callback result projection failed: {error}")
            }
            Self::Cancelled => write!(f, "native callback result channel closed before a value"),
        }
    }
}

impl std::error::Error for NativeCallbackError {}

/// Rootless source for one selected module-function application.
///
/// The target is canonical scalar identity and `arguments` retains one bounded
/// semantic recipe per argument in invocation order. No ETF tree, execution
/// word, or heap owner crosses scheduler ingress.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a selected MFA source must enter the scheduler or be retired"]
pub struct SelectedApplyMfaSource {
    module: Option<Atom>,
    function: Option<Atom>,
    arguments: Option<Vec<SelectedEtfTermBuildRecipe>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for SelectedApplyMfaSource {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedApplyMfaSource")
            .field("module", &self.module.as_ref())
            .field("function", &self.function.as_ref())
            .field("value_count", &self.arguments.as_ref().map_or(0, Vec::len))
            .finish()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedApplyMfaSource {
    const LIMITS: SelectedEtfTermBuildLimits =
        SelectedEtfTermBuildLimits::new(65_536, 32 * 1024 * 1024);

    /// Compile one MFA argument cohort into scheduler-neutral recipes.
    ///
    /// # Errors
    ///
    /// Returns the first recipe construction failure when an argument exceeds
    /// selected encoding limits or has invalid VM identity. The complete
    /// source is published only after every argument succeeds.
    pub fn from_etf(
        module: Atom,
        function: Atom,
        args: &[EtfTerm],
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<Self, SelectedEtfTermBuildRecipeFailure> {
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(args.len())
            .map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
        for argument in args {
            arguments.push(SelectedEtfTermBuildRecipe::from_structurally_validated(
                argument,
                identity_domain,
                Self::LIMITS,
            )?);
        }
        Ok(Self {
            module: Some(module),
            function: Some(function),
            arguments: Some(arguments),
        })
    }

    /// Number of destination-neutral arguments retained by this source.
    #[must_use]
    pub fn value_count(&self) -> usize {
        self.arguments
            .as_ref()
            .expect("an available selected MFA source retains its arguments")
            .len()
    }

    /// Consume this source into its target and ordered argument recipes.
    #[must_use]
    pub fn into_parts(mut self) -> (Atom, Atom, Vec<SelectedEtfTermBuildRecipe>) {
        (
            self.module
                .take()
                .expect("a selected MFA source yields its module once"),
            self.function
                .take()
                .expect("a selected MFA source yields its function once"),
            self.arguments
                .take()
                .expect("a selected MFA source yields its arguments once"),
        )
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for SelectedApplyMfaSource {
    fn drop(&mut self) {
        let parts = (
            self.module.take(),
            self.function.take(),
            self.arguments.take(),
        );
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(parts)))
        {
            retire_panic_payload_contained(incident);
        }
    }
}

/// Rootless callable identity for one selected native fun application.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Debug)]
pub enum SelectedNativeApplyFunTarget {
    /// The supplied ETF value is not callable; the current selected lifecycle
    /// terminal closes its receiver until `undef` parity lands.
    Invalid,
    /// An external `fun M:F/A` callable.
    External {
        /// Defining module.
        module: Atom,
        /// Exported function.
        function: Atom,
        /// Arity encoded in the fun value.
        arity: u32,
    },
    /// A wire-decoded local fun whose lambda is resolved from current code.
    Local {
        /// Defining module.
        module: Atom,
        /// Callable arity, excluding the captured environment.
        arity: u32,
        /// Fun-table index within the defining module.
        index: u32,
        /// Digest of the defining module's fun body.
        new_uniq: [u8; 16],
        /// Ordered captured-value count at the end of the value recipe cohort.
        environment_len: usize,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeApplyFunTarget {
    /// Defining module when this value is callable.
    #[must_use]
    pub fn module(&self) -> Option<&Atom> {
        match self {
            Self::Invalid => None,
            Self::External { module, .. } | Self::Local { module, .. } => Some(module),
        }
    }
}

/// Move-only selected native-fun source compiled before scheduler ingress.
///
/// The target carries only canonical scalar identity. `values` contains the
/// argument recipes followed by the local fun's captured environment, all in
/// invocation order. No ETF tree, execution word, or heap owner crosses the
/// host-operation channel.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a selected native fun source must enter the scheduler or be retired"]
pub struct SelectedNativeApplyFunSource {
    target: SelectedNativeApplyFunTarget,
    values: Vec<SelectedEtfTermBuildRecipe>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for SelectedNativeApplyFunSource {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedNativeApplyFunSource")
            .field("target", &self.target)
            .field("value_count", &self.values.len())
            .finish()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeApplyFunSource {
    const LIMITS: SelectedEtfTermBuildLimits =
        SelectedEtfTermBuildLimits::new(65_536, 32 * 1024 * 1024);

    fn recipe(
        value: &EtfTerm,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<SelectedEtfTermBuildRecipe, SelectedEtfTermBuildRecipeFailure> {
        SelectedEtfTermBuildRecipe::from_structurally_validated(
            value,
            identity_domain,
            Self::LIMITS,
        )
    }

    /// Compile one fun and argument cohort into scheduler-neutral recipes.
    ///
    /// # Errors
    ///
    /// Returns the recipe construction failure when the fun or an argument
    /// exceeds selected encoding limits or has invalid VM identity.
    pub fn from_etf(
        fun: &EtfTerm,
        args: &[EtfTerm],
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<Self, SelectedEtfTermBuildRecipeFailure> {
        let (target, captures) = match fun {
            EtfTerm::Export(fun) => (
                SelectedNativeApplyFunTarget::External {
                    module: fun.module.clone(),
                    function: fun.function.clone(),
                    arity: u32::from(fun.arity),
                },
                &[][..],
            ),
            EtfTerm::NewFun(fun) => {
                identity_domain.classify_pid(fun.pid.clone(), None)?;
                (
                    SelectedNativeApplyFunTarget::Local {
                        module: fun.module.clone(),
                        arity: u32::from(fun.arity),
                        index: fun.index,
                        new_uniq: fun.uniq,
                        environment_len: fun.free_vars.len(),
                    },
                    fun.free_vars.as_slice(),
                )
            }
            _ => {
                let _validated = Self::recipe(fun, identity_domain)?;
                (SelectedNativeApplyFunTarget::Invalid, &[][..])
            }
        };
        let value_count = args
            .len()
            .checked_add(captures.len())
            .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(value_count)
            .map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
        for value in args.iter().chain(captures) {
            values.push(Self::recipe(value, identity_domain)?);
        }
        Ok(Self { target, values })
    }

    /// Number of destination-neutral values retained by this source.
    #[must_use]
    pub fn value_count(&self) -> usize {
        self.values.len()
    }

    /// Consume this source into its rootless target and ordered recipes.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        SelectedNativeApplyFunTarget,
        Vec<SelectedEtfTermBuildRecipe>,
    ) {
        (self.target, self.values)
    }
}

/// A cloneable, `Send` handle a native operation uses to apply an Erlang
/// fun/MFA on the VM and await the result. Obtain one from
/// `Scheduler::native_callback_handle` (`dreamvm-sched` re-export).
#[derive(Clone)]
pub struct NativeCallbackHandle {
    host_op_tx: HostOpSender,
    pending: NativeApplyPending,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    atom_table: Arc<AtomTable>,
    next_token: Arc<AtomicU64>,
}

impl NativeCallbackHandle {
    /// Build a handle from the scheduler's native-callback wiring. Called by
    /// `Scheduler::native_callback_handle`; not constructed directly by
    /// consumers.
    ///
    /// `next_token` is the scheduler-owned shared token counter: every handle a
    /// given scheduler hands out (the epmd consumer, an `erl_tracer`, the
    /// per-slot `sni_fun` handle) share one counter so their tokens never
    /// collide in the one shared [`NativeApplyPending`] map.
    pub fn new(
        host_op_tx: HostOpSender,
        pending: NativeApplyPending,
        atom_table: Arc<AtomTable>,
        next_token: Arc<AtomicU64>,
    ) -> Self {
        #[cfg(feature = "term-heap-kernel-migration")]
        let _ = atom_table;
        Self {
            host_op_tx,
            pending,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            atom_table,
            next_token,
        }
    }

    /// Convert callback arguments from ETF into the off-heap terms a
    /// [`HostOp`] carries.
    ///
    /// Each argument is converted and detached in one step: the intermediate
    /// scheduler-heap [`Term`](dreamvm_term::Term) is consumed by
    /// [`OffHeapTerm::detach`] immediately and never outlives the closure, so
    /// only the off-heap vector is built.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn detach_args(&self, args: &[EtfTerm]) -> Result<Vec<OffHeapTerm>, NativeCallbackError> {
        args.iter()
            .map(|a| {
                etf_to_dream_in_domain(a, &self.atom_table, self.host_op_tx.identity_domain(), None)
                    .map(|term| OffHeapTerm::detach(&term))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(NativeCallbackError::ArgConversion)
    }

    /// Queue `catch module:function(args)` on the VM and return the receiver the
    /// outcome will be sent down. Non-blocking; does no VM work itself.
    ///
    /// `args` are ETF terms (the `Send`-safe currency the native sites and the
    /// wire already speak). The default runtime converts them to VM terms next
    /// to the caller. The selected runtime compiles the complete rootless
    /// semantic source before publishing either a result sender or HostOp.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallbackError::ArgConversion`] when a default-runtime
    /// argument cannot become a DREAM term,
    /// `NativeCallbackError::SelectedPreparation` when selected semantic
    /// preparation fails, or [`NativeCallbackError::SchedulerGone`] when the VM
    /// is no longer accepting callback work.
    ///
    /// # Panics
    ///
    /// Panics if the internal pending-registry mutex is poisoned, i.e.
    /// another thread holding it panicked earlier. This method never
    /// panics while holding the lock itself.
    pub fn request(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<EtfTerm>,
    ) -> Result<NativeCallbackReceiver, NativeCallbackError> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let dream_args = self.detach_args(&args)?;
        #[cfg(feature = "term-heap-kernel-migration")]
        let source = SelectedApplyMfaSource::from_etf(
            module,
            function,
            &args,
            self.host_op_tx.identity_domain(),
        )
        .map_err(NativeCallbackError::SelectedPreparation)?;

        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();

        // Deposit the move-only sender before pushing the op. The drain pops it
        // back out by token; the default HostOp carrier also remains Clone + Eq.
        self.pending
            .lock()
            .expect("native-apply registry poisoned")
            .insert(token, NativeCallbackSender { inner: reply_tx });

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let operation = HostOp::ApplyMfaNative {
            token,
            module,
            function,
            args: dream_args,
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let operation = HostOp::ApplyMfaNative { token, source };

        self.host_op_tx.send(operation).map_err(|_| {
            // Scheduler gone: reclaim the deposited sender so it does not leak.
            self.pending
                .lock()
                .expect("native-apply registry poisoned")
                .remove(&token);
            NativeCallbackError::SchedulerGone
        })?;

        Ok(NativeCallbackReceiver { inner: reply_rx })
    }

    /// Apply `catch module:function(args)` on the VM and await the outcome.
    ///
    /// The `async` convenience over [`Self::request`]. Awaits off the scheduler
    /// thread on the caller's own task.
    ///
    /// # Errors
    ///
    /// Returns the dispatch errors from [`Self::request`], or
    /// [`NativeCallbackError::Cancelled`] if the VM stops before producing a
    /// result, the default runtime cannot encode the outcome, or the selected
    /// runtime reaches its current unresolved-MFA close terminal. Returns
    /// the selected `NativeCallbackError::ResultProjection` variant if result
    /// encoding or off-scheduler projection fails.
    ///
    /// # Cancellation
    ///
    /// Dropping the future after dispatch leaves the native apply running to
    /// completion on the scheduler. Its result is discarded (the receiver is
    /// dropped); the registry entry is reclaimed when the scheduler sends the
    /// outcome or shuts down.
    pub async fn apply(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<EtfTerm>,
    ) -> Result<EtfTerm, NativeCallbackError> {
        let rx = self.request(module, function, args)?;
        rx.await.map_err(|error| match error {
            NativeCallbackReceiveError::Closed => NativeCallbackError::Cancelled,
            #[cfg(feature = "term-heap-kernel-migration")]
            NativeCallbackReceiveError::Projection(error) => {
                NativeCallbackError::ResultProjection(error)
            }
        })
    }

    /// Queue `catch Fun(args)` on the VM and return the receiver the outcome will
    /// be sent down. Non-blocking; does no VM work itself.
    ///
    /// The fun sibling of [`Self::request`]: the target is a closure value, not
    /// an `M:F`. This is the path the fun-valued consumers need (a TLS
    /// `sni_fun` / `verify_fun` is `fun((...)) -> ...`, not a module/function
    /// pair). `fun` and `args` are ETF terms (the `Send`-safe currency the native
    /// sites speak; a consumer holding a live DREAM closure encodes it with
    /// `dream_to_etf` first). The default runtime converts them to VM terms here.
    /// The selected runtime retains bounded semantic recipes until scheduler
    /// admission. In either case, the drain resolves a wire-decoded `NEW_FUN_EXT`
    /// closure to its loaded lambda before entering it, the same fixup the
    /// interpreter's own `binary_to_term`-sourced `apply/2` uses.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallbackError::ArgConversion`] when the default runtime
    /// cannot convert the fun or an argument into a DREAM term,
    /// `NativeCallbackError::SelectedPreparation` when selected semantic
    /// preparation fails, or
    /// [`NativeCallbackError::SchedulerGone`] when the VM is no longer
    /// accepting callback work.
    ///
    /// # Panics
    ///
    /// Panics if the internal pending-registry mutex is poisoned, i.e.
    /// another thread holding it panicked earlier. This method never
    /// panics while holding the lock itself.
    pub fn request_fun(
        &self,
        fun: EtfTerm,
        args: Vec<EtfTerm>,
    ) -> Result<NativeCallbackReceiver, NativeCallbackError> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let dream_fun = etf_to_dream_in_domain(
            &fun,
            &self.atom_table,
            self.host_op_tx.identity_domain(),
            None,
        )
        .map_err(NativeCallbackError::ArgConversion)?;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let dream_args = self.detach_args(&args)?;
        #[cfg(feature = "term-heap-kernel-migration")]
        let source =
            SelectedNativeApplyFunSource::from_etf(&fun, &args, self.host_op_tx.identity_domain())
                .map_err(NativeCallbackError::SelectedPreparation)?;

        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();

        // Deposit the sender before pushing the op (see [`Self::request`]).
        self.pending
            .lock()
            .expect("native-apply registry poisoned")
            .insert(token, NativeCallbackSender { inner: reply_tx });

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let operation = HostOp::ApplyFunNative {
            token,
            fun: OffHeapTerm::detach(&dream_fun),
            args: dream_args,
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let operation = HostOp::ApplyFunNative { token, source };

        self.host_op_tx.send(operation).map_err(|_| {
            self.pending
                .lock()
                .expect("native-apply registry poisoned")
                .remove(&token);
            NativeCallbackError::SchedulerGone
        })?;

        Ok(NativeCallbackReceiver { inner: reply_rx })
    }

    /// Apply `catch Fun(args)` on the VM and await the outcome.
    ///
    /// The `async` convenience over [`Self::request_fun`]. Awaits off the
    /// scheduler thread on the caller's own task.
    ///
    /// # Errors
    ///
    /// Returns the dispatch errors from [`Self::request_fun`], or
    /// [`NativeCallbackError::Cancelled`] if the VM stops before producing a
    /// result, the default runtime cannot encode the outcome, or the selected
    /// runtime reaches its current unresolved-fun close terminal. Returns
    /// the selected `NativeCallbackError::ResultProjection` variant if result
    /// encoding or off-scheduler projection fails.
    ///
    /// # Cancellation
    ///
    /// Dropping the future after dispatch leaves the native apply running to
    /// completion on the scheduler. Its result is discarded (the receiver is
    /// dropped); the registry entry is reclaimed when the scheduler sends the
    /// outcome or shuts down.
    pub async fn apply_fun(
        &self,
        fun: EtfTerm,
        args: Vec<EtfTerm>,
    ) -> Result<EtfTerm, NativeCallbackError> {
        let rx = self.request_fun(fun, args)?;
        rx.await.map_err(|error| match error {
            NativeCallbackReceiveError::Closed => NativeCallbackError::Cancelled,
            #[cfg(feature = "term-heap-kernel-migration")]
            NativeCallbackReceiveError::Projection(error) => {
                NativeCallbackError::ResultProjection(error)
            }
        })
    }
}

thread_local! {
    /// The native-callback handle the scheduler driving the current slot
    /// installed, so an on-slot BIF can capture a handle without a layer edge to
    /// `dreamvm-sched`. `None` outside a slot (unit tests, off-slot BIF calls);
    /// a BIF that finds `None` treats the native-callback path as unavailable
    /// (for example, dynamic `sni_fun` reports that the callback path is
    /// unavailable).
    ///
    /// The scheduler installs a per-slot clone and clears it after the slot,
    /// preserving VM isolation when schedulers share a thread.
    static CURRENT_NATIVE_CALLBACK: RefCell<Option<NativeCallbackHandle>> =
        const { RefCell::new(None) };
}

/// Install `handle` as the native-callback handle for the running scheduler
/// slot. Paired with [`clear_current_native_callback_handle`] at slot end;
/// mirrors `async_bif::set_current_vm_state`.
pub fn set_current_native_callback_handle(handle: NativeCallbackHandle) {
    CURRENT_NATIVE_CALLBACK.with(|c| *c.borrow_mut() = Some(handle));
}

/// Remove the native-callback handle from the slot-scoped thread-local.
pub fn clear_current_native_callback_handle() {
    CURRENT_NATIVE_CALLBACK.with(|c| *c.borrow_mut() = None);
}

/// The native-callback handle for the scheduler slot currently active on this
/// thread, if any. An on-slot BIF (`ssl:listen/2`, `ssl:transport_accept/1`)
/// captures it to apply an Erlang fun/MFA on the VM off the scheduler.
pub fn current_native_callback_handle() -> Option<NativeCallbackHandle> {
    CURRENT_NATIVE_CALLBACK.with(|c| c.borrow().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "term-heap-kernel-migration")]
    use core::convert::Infallible;
    #[cfg(feature = "term-heap-kernel-migration")]
    use std::any::Any;
    #[cfg(feature = "term-heap-kernel-migration")]
    use std::sync::atomic::AtomicUsize;

    #[cfg(feature = "term-heap-kernel-migration")]
    use dreamvm_gc::{ProcessHeap, Rootset};
    #[cfg(feature = "term-heap-kernel-migration")]
    use dreamvm_term::{
        AtomIndex, MagicPayload, MagicReferenceSaveError, OwnedTerm, PreparedTermBuildPlan,
        SchedulerTermLease, TermBuildRootMap, TermDomainOwner, VmIdentityDomain,
        VmIdentityRuntimeOwner, atom_registry,
    };

    fn callback_channel() -> (NativeCallbackSender, NativeCallbackReceiver) {
        let (sender, receiver) = oneshot::channel();
        (
            NativeCallbackSender { inner: sender },
            NativeCallbackReceiver { inner: receiver },
        )
    }

    #[test]
    fn receiver_remains_send_and_unpin() {
        fn assert_send_unpin<T: Send + Unpin>() {}

        assert_send_unpin::<NativeCallbackReceiver>();
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_encoded(source: dreamvm_term::OwnedTerm) -> dreamvm_etf::SelectedOwnedEtfTerm {
        let mut session = dreamvm_etf::SelectedOwnedEtfEncodeSession::new(source);
        loop {
            match session.resume(2) {
                dreamvm_etf::SelectedOwnedEtfEncodeProgress::Pending { session: next, .. } => {
                    session = next
                }
                dreamvm_etf::SelectedOwnedEtfEncodeProgress::NeedCapacity {
                    session: mut next,
                    required,
                    ..
                } => {
                    next.reserve_work_capacity(required)
                        .expect("the test cursor can grow");
                    session = next;
                }
                dreamvm_etf::SelectedOwnedEtfEncodeProgress::Ready { encoded, .. } => {
                    return encoded;
                }
                dreamvm_etf::SelectedOwnedEtfEncodeProgress::Failed { error, .. } => {
                    panic!("selected test value must encode: {error}");
                }
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    struct SelectedOwnedFixture {
        _runtime: VmIdentityRuntimeOwner,
        _term_owner: TermDomainOwner,
        _lease: SchedulerTermLease,
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn materialize_owned(
        plan: PreparedTermBuildPlan,
        identity_domain: VmIdentityDomain,
    ) -> (OwnedTerm, SelectedOwnedFixture) {
        let runtime = VmIdentityRuntimeOwner::new(identity_domain);
        let (term_owner, lease) = runtime.claim_term_domain_owner().expect("term domain");
        let mut heap = ProcessHeap::new_in_term_domain(&lease).expect("selected process heap");
        let commit = heap
            .with_term_scope(|mut scope| {
                scope
                    .prepare_term_build(
                        &lease,
                        plan,
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                            .expect("empty complete inventory"),
                        |atom| Ok::<AtomIndex, Infallible>(atom_registry::intern_atom(&atom)),
                        |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                    )
                    .expect("prepare selected test value")
                    .build()
            })
            .expect("build selected test value");
        let mut output = heap.with_term_scope(|scope| scope.nil());
        commit.into_parts().0.publish_into(&mut output);
        let owned = heap
            .with_term_scope(|mut scope| scope.detach_owned_term(&lease, output))
            .expect("detach selected test value");
        drop(heap);
        (
            owned,
            SelectedOwnedFixture {
                _runtime: runtime,
                _term_owner: term_owner,
                _lease: lease,
            },
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    struct SaveCounter {
        calls: AtomicUsize,
        rejection: Option<MagicReferenceSaveError>,
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn track_magic_save(
        opaque: &Arc<dyn Any + Send + Sync>,
        _reference: &dreamvm_term::Ref,
    ) -> Result<(), MagicReferenceSaveError> {
        let counter = opaque
            .downcast_ref::<SaveCounter>()
            .expect("save counter payload");
        counter.calls.fetch_add(1, Ordering::SeqCst);
        match counter.rejection {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_magic_encoded(
        rejection: Option<MagicReferenceSaveError>,
    ) -> (
        dreamvm_etf::SelectedOwnedEtfTerm,
        Arc<SaveCounter>,
        dreamvm_term::Ref,
        SelectedOwnedFixture,
    ) {
        let identity_domain = VmIdentityDomain::new();
        let reference = identity_domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(71))
            .expect("same-VM magic identity");
        let counter = Arc::new(SaveCounter {
            calls: AtomicUsize::new(0),
            rejection,
        });
        let payload = MagicPayload::with_save_hook(Arc::clone(&counter), track_magic_save);
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.magic_reference(reference.clone(), payload)?;
            builder.select_result(value)
        })
        .expect("magic reference plan");
        let (owned, fixture) = materialize_owned(plan, identity_domain);
        (selected_encoded(owned), counter, reference, fixture)
    }

    #[test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn receiver_preserves_nonblocking_and_blocking_modes() {
        let (sender, mut receiver) = callback_channel();
        assert!(matches!(
            receiver.try_recv(),
            Err(NativeCallbackTryRecvError::Empty)
        ));
        sender
            .send(EtfTerm::Atom(Atom::known("ready")))
            .expect("the open receiver accepts one result");
        assert_eq!(
            receiver.try_recv().expect("the buffered result is ready"),
            EtfTerm::Atom(Atom::known("ready"))
        );

        let (sender, receiver) = callback_channel();
        sender
            .send(EtfTerm::SmallInteger(7))
            .expect("the open blocking receiver accepts one result");
        assert_eq!(
            receiver
                .blocking_recv()
                .expect("blocking receive completes"),
            EtfTerm::SmallInteger(7)
        );
    }

    #[tokio::test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    async fn receiver_preserves_await_and_close_modes() {
        let (sender, receiver) = callback_channel();
        sender
            .send(EtfTerm::Nil)
            .expect("the open async receiver accepts one result");
        assert_eq!(receiver.await.expect("await completes"), EtfTerm::Nil);

        let (sender, mut receiver) = callback_channel();
        receiver.close();
        assert!(sender.send(EtfTerm::Nil).is_err());
        assert!(matches!(
            receiver.try_recv(),
            Err(NativeCallbackTryRecvError::Closed)
        ));
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_receiver_projects_return_and_caught_exit_off_scheduler() {
        for outcome in [
            SelectedNativeApplyOutcome::Return,
            SelectedNativeApplyOutcome::CaughtExit,
        ] {
            let encoded = selected_encoded(dreamvm_term::OwnedTerm::portable_atom(Atom::known(
                "selected_value",
            )));
            let (sender, mut receiver) = callback_channel();
            assert!(
                sender
                    .send_selected(SelectedNativeApplyReply::new(outcome, encoded))
                    .is_ok(),
                "the selected reply is buffered exactly once"
            );
            let value = receiver
                .try_recv()
                .expect("the native consumer performs selected projection");
            let expected = EtfTerm::Atom(Atom::known("selected_value"));
            if outcome == SelectedNativeApplyOutcome::Return {
                assert_eq!(value, expected);
            } else {
                assert_eq!(
                    value,
                    EtfTerm::Tuple(vec![EtfTerm::Atom(Atom::known("EXIT")), expected])
                );
            }
        }
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_send_refusal_returns_the_exact_unprojected_reply() {
        let encoded = selected_encoded(dreamvm_term::OwnedTerm::portable_nil());
        let (sender, receiver) = callback_channel();
        drop(receiver);
        let rejected = sender
            .send_selected(SelectedNativeApplyReply::new(
                SelectedNativeApplyOutcome::Return,
                encoded,
            ))
            .expect_err("a closed receiver returns the exact selected reply");
        drop(rejected);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_magic_save_follows_decode_and_never_replays() {
        let (encoded, saves, reference, _fixture) = selected_magic_encoded(None);
        assert_eq!(saves.calls.load(Ordering::SeqCst), 0);
        let (sender, mut receiver) = callback_channel();
        sender
            .send_selected(SelectedNativeApplyReply::new(
                SelectedNativeApplyOutcome::Return,
                encoded,
            ))
            .expect("open receiver accepts selected reply");
        assert_eq!(saves.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            receiver.try_recv().expect("projection succeeds"),
            EtfTerm::Reference(reference.to_erly())
        );
        assert_eq!(saves.calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            receiver.try_recv(),
            Err(NativeCallbackTryRecvError::Closed)
        ));
        assert_eq!(saves.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_decode_failure_and_receiver_drop_publish_no_magic_save() {
        let (encoded, saves, _reference, _fixture) = selected_magic_encoded(None);
        let (source, _chunks, deferred_magic) = encoded.into_parts();
        let malformed = SelectedNativeApplyReply {
            outcome: SelectedNativeApplyOutcome::Return,
            source: Some(source),
            chunks: vec![Box::from([0xff])],
            deferred_magic,
        };
        let (sender, mut receiver) = callback_channel();
        sender
            .send_selected(malformed)
            .expect("open receiver accepts malformed test reply");
        assert!(matches!(
            receiver.try_recv(),
            Err(NativeCallbackTryRecvError::Projection(
                NativeCallbackProjectionError::Decode(_)
            ))
        ));
        assert_eq!(saves.calls.load(Ordering::SeqCst), 0);

        let (encoded, saves, _reference, _fixture) = selected_magic_encoded(None);
        let (sender, receiver) = callback_channel();
        sender
            .send_selected(SelectedNativeApplyReply::new(
                SelectedNativeApplyOutcome::Return,
                encoded,
            ))
            .expect("open receiver buffers selected reply");
        drop(receiver);
        assert_eq!(saves.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_magic_save_failure_is_typed_and_not_replayed() {
        let (encoded, saves, _reference, _fixture) =
            selected_magic_encoded(Some(MagicReferenceSaveError::IdentityCollision));
        let (sender, mut receiver) = callback_channel();
        sender
            .send_selected(SelectedNativeApplyReply::new(
                SelectedNativeApplyOutcome::Return,
                encoded,
            ))
            .expect("open receiver accepts selected reply");
        assert!(matches!(
            receiver.try_recv(),
            Err(NativeCallbackTryRecvError::Projection(
                NativeCallbackProjectionError::MagicReferenceSave(
                    MagicReferenceSaveError::IdentityCollision
                )
            ))
        ));
        assert_eq!(saves.calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            receiver.try_recv(),
            Err(NativeCallbackTryRecvError::Closed)
        ));
        assert_eq!(saves.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_projection_preserves_the_chronological_first_failure() {
        assert!(matches!(
            SelectedNativeApplyReply::first_projection_error(
                Some(NativeCallbackProjectionError::BufferAllocation),
                true,
            ),
            Some(NativeCallbackProjectionError::BufferAllocation)
        ));
        assert!(matches!(
            SelectedNativeApplyReply::first_projection_error(None, true),
            Some(NativeCallbackProjectionError::RetirementIncident)
        ));
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_receiver_preserves_blocking_mode() {
        let (sender, receiver) = callback_channel();
        sender
            .send_selected(SelectedNativeApplyReply::new(
                SelectedNativeApplyOutcome::CaughtExit,
                selected_encoded(OwnedTerm::portable_nil()),
            ))
            .expect("open receiver accepts selected reply");
        assert_eq!(
            receiver
                .blocking_recv()
                .expect("selected blocking receive succeeds"),
            EtfTerm::Tuple(vec![EtfTerm::Atom(Atom::known("EXIT")), EtfTerm::Nil])
        );
    }

    #[tokio::test]
    #[cfg(feature = "term-heap-kernel-migration")]
    async fn selected_receiver_preserves_await_and_close_modes() {
        let (sender, receiver) = callback_channel();
        assert!(receiver.is_empty());
        assert!(!receiver.is_terminated());
        sender
            .send_selected(SelectedNativeApplyReply::new(
                SelectedNativeApplyOutcome::Return,
                selected_encoded(OwnedTerm::portable_small(17).expect("portable small")),
            ))
            .expect("open receiver accepts selected reply");
        assert!(!receiver.is_empty());
        assert_eq!(
            receiver.await.expect("selected await succeeds"),
            EtfTerm::SmallInteger(17)
        );

        let (sender, mut receiver) = callback_channel();
        receiver.close();
        let rejected = sender
            .send_selected(SelectedNativeApplyReply::new(
                SelectedNativeApplyOutcome::Return,
                selected_encoded(OwnedTerm::portable_nil()),
            ))
            .expect_err("closed selected receiver returns exact reply");
        drop(rejected);
        assert!(matches!(
            receiver.try_recv(),
            Err(NativeCallbackTryRecvError::Closed)
        ));
        assert!(receiver.is_terminated());
    }

    fn handle() -> NativeCallbackHandle {
        let (tx, _rx) = std::sync::mpsc::channel();
        NativeCallbackHandle::new(
            HostOpSender::without_wake_in_domain(tx, dreamvm_term::VmIdentityDomain::new()),
            Arc::new(std::sync::Mutex::new(HashMap::new())),
            Arc::new(AtomTable::default()),
            Arc::new(AtomicU64::new(0)),
        )
    }

    fn handle_with_receiver() -> (
        NativeCallbackHandle,
        std::sync::mpsc::Receiver<HostOp>,
        dreamvm_term::VmIdentityDomain,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let domain = dreamvm_term::VmIdentityDomain::new();
        (
            NativeCallbackHandle::new(
                HostOpSender::without_wake_in_domain(tx, domain.clone()),
                Arc::new(std::sync::Mutex::new(HashMap::new())),
                Arc::new(AtomTable::default()),
                Arc::new(AtomicU64::new(0)),
            ),
            rx,
            domain,
        )
    }

    #[test]
    fn thread_local_install_read_clear_round_trips() {
        // No handle installed on a fresh thread.
        assert!(current_native_callback_handle().is_none());

        set_current_native_callback_handle(handle());
        assert!(
            current_native_callback_handle().is_some(),
            "installed handle must be readable on the same thread"
        );

        clear_current_native_callback_handle();
        assert!(
            current_native_callback_handle().is_none(),
            "cleared slot must read back None"
        );
    }

    #[test]
    fn shared_token_counter_does_not_repeat_across_clones() {
        // Two clones of the same handle share the token counter (Arc), so a
        // request through each lands under a DISTINCT token in the one pending
        // map -- the invariant that lets the per-slot sni_fun handle coexist
        // with the epmd consumer's handle without clobbering senders.
        let h1 = handle();
        let h2 = h1.clone();
        let a = h1.next_token.fetch_add(1, Ordering::Relaxed);
        let b = h2.next_token.fetch_add(1, Ordering::Relaxed);
        assert_ne!(a, b, "clones must not hand out the same token");
    }

    #[test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn mfa_request_classifies_nested_exact_current_and_stale_identities() {
        let (handle, rx, domain) = handle_with_receiver();
        let exact = erly_symbols::Pid::new(Atom::known("nonode@nohost"), 7, 0, 0);
        let stale = erly_symbols::Pid::new(Atom::known("nonode@nohost"), 8, 0, 1);

        let _reply = handle
            .request(
                Atom::known("erlang"),
                Atom::known("self"),
                vec![EtfTerm::Tuple(vec![
                    EtfTerm::Pid(exact),
                    EtfTerm::Pid(stale),
                ])],
            )
            .expect("callback request queues");

        let HostOp::ApplyMfaNative { args, .. } = rx.try_recv().expect("request queued") else {
            panic!("expected MFA callback request");
        };
        let dreamvm_term::ReprView::Tuple(elements) = args[0].as_term().view() else {
            panic!("expected nested tuple argument");
        };
        let dreamvm_term::ReprView::Pid(exact) = elements[0].view() else {
            panic!("expected exact pid");
        };
        let dreamvm_term::ReprView::Pid(stale) = elements[1].view() else {
            panic!("expected stale pid");
        };
        assert!(exact.local_parts(&domain).is_some());
        assert!(!stale.is_internal());
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_mfa_source_retains_target_and_argument_order() {
        let (handle, rx, _domain) = handle_with_receiver();

        let _reply = handle
            .request(
                Atom::known("erlang"),
                Atom::known("element"),
                vec![
                    EtfTerm::Atom(Atom::known("first")),
                    EtfTerm::Tuple(vec![EtfTerm::Atom(Atom::known("second"))]),
                ],
            )
            .expect("selected callback request queues");
        let HostOp::ApplyMfaNative { source, .. } =
            rx.try_recv().expect("selected MFA request queued")
        else {
            panic!("expected selected MFA callback request");
        };
        assert_eq!(source.value_count(), 2);
        let (module, function, arguments) = source.into_parts();
        assert_eq!(module, Atom::known("erlang"));
        assert_eq!(function, Atom::known("element"));
        let atoms = arguments
            .iter()
            .map(|recipe| {
                let mut atoms = Vec::new();
                recipe
                    .try_for_each_atom(|atom| {
                        atoms.push(atom.as_str().to_owned());
                        Ok::<_, core::convert::Infallible>(())
                    })
                    .unwrap();
                atoms
            })
            .collect::<Vec<_>>();
        assert_eq!(atoms, [["first"], ["second"]]);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_mfa_preparation_failure_publishes_nothing() {
        let (handle, rx, _domain) = handle_with_receiver();
        let oversized = EtfTerm::Tuple(vec![EtfTerm::Nil; 65_536]);

        assert!(matches!(
            handle.request(
                Atom::known("erlang"),
                Atom::known("identity"),
                vec![oversized],
            ),
            Err(NativeCallbackError::SelectedPreparation(
                SelectedEtfTermBuildRecipeFailure::Capacity
            ))
        ));
        assert_eq!(handle.next_token.load(Ordering::Relaxed), 0);
        assert!(
            handle
                .pending
                .lock()
                .expect("native-apply registry remains healthy")
                .is_empty()
        );
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn fun_request_classifies_nested_identity_in_the_fun_and_arguments() {
        let (handle, rx, domain) = handle_with_receiver();
        let exact_ref =
            erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[9]).expect("valid ref");
        let foreign_ref =
            erly_symbols::Ref::new(Atom::known("peer@host"), 2, &[10]).expect("valid ref");

        let _reply = handle
            .request_fun(
                EtfTerm::Tuple(vec![EtfTerm::Reference(exact_ref)]),
                vec![EtfTerm::Tuple(vec![EtfTerm::Reference(foreign_ref)])],
            )
            .expect("callback request queues");

        let HostOp::ApplyFunNative { fun, args, .. } = rx.try_recv().expect("request queued")
        else {
            panic!("expected fun callback request");
        };
        let dreamvm_term::ReprView::Tuple(fun_elements) = fun.as_term().view() else {
            panic!("expected tuple fun probe");
        };
        let dreamvm_term::ReprView::Ref(exact) = fun_elements[0].view() else {
            panic!("expected exact ref");
        };
        assert!(exact.local_parts(&domain).is_some());

        let dreamvm_term::ReprView::Tuple(arg_elements) = args[0].as_term().view() else {
            panic!("expected tuple argument probe");
        };
        let dreamvm_term::ReprView::Ref(foreign) = arg_elements[0].view() else {
            panic!("expected foreign ref");
        };
        assert!(!foreign.is_internal());
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_local_fun_source_retains_argument_then_capture_order() {
        let (handle, rx, _domain) = handle_with_receiver();
        let creator = erly_symbols::Pid::new(Atom::known("nonode@nohost"), 7, 0, 0);
        let fun = EtfTerm::new_fun(erly_etf::NewFun {
            size: 0,
            arity: 1,
            uniq: [9; 16],
            index: 13,
            module: Atom::known("callback_fixture"),
            old_index: 2,
            old_uniq: 3,
            pid: creator,
            free_vars: vec![
                EtfTerm::Atom(Atom::known("capture_one")),
                EtfTerm::Atom(Atom::known("capture_two")),
            ],
        });

        let _reply = handle
            .request_fun(fun, vec![EtfTerm::Atom(Atom::known("argument"))])
            .expect("selected callback request queues");
        let HostOp::ApplyFunNative { source, .. } =
            rx.try_recv().expect("selected fun request queued")
        else {
            panic!("expected selected fun callback request");
        };
        let (target, values) = source.into_parts();
        let SelectedNativeApplyFunTarget::Local {
            module,
            arity,
            index,
            new_uniq,
            environment_len,
        } = target
        else {
            panic!("expected selected local fun target");
        };
        assert_eq!(module, Atom::known("callback_fixture"));
        assert_eq!(arity, 1);
        assert_eq!(index, 13);
        assert_eq!(new_uniq, [9; 16]);
        assert_eq!(environment_len, 2);
        let names = values
            .iter()
            .map(|recipe| {
                let mut names = Vec::new();
                recipe
                    .try_for_each_atom(|atom| {
                        names.push(atom.as_str().to_owned());
                        Ok::<_, core::convert::Infallible>(())
                    })
                    .unwrap();
                names
            })
            .collect::<Vec<_>>();
        assert_eq!(names, [["argument"], ["capture_one"], ["capture_two"]]);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_external_fun_source_retains_exact_mfa_and_arguments() {
        let (handle, rx, _domain) = handle_with_receiver();
        let fun = EtfTerm::Export(erly_etf::Export {
            module: Atom::known("erlang"),
            function: Atom::known("element"),
            arity: 2,
        });

        let _reply = handle
            .request_fun(
                fun,
                vec![
                    EtfTerm::SmallInteger(2),
                    EtfTerm::Atom(Atom::known("tuple")),
                ],
            )
            .expect("selected external callback request queues");
        let HostOp::ApplyFunNative { source, .. } =
            rx.try_recv().expect("selected fun request queued")
        else {
            panic!("expected selected fun callback request");
        };
        let (target, values) = source.into_parts();
        let SelectedNativeApplyFunTarget::External {
            module,
            function,
            arity,
        } = target
        else {
            panic!("expected selected external fun target");
        };
        assert_eq!(module, Atom::known("erlang"));
        assert_eq!(function, Atom::known("element"));
        assert_eq!(arity, 2);
        assert_eq!(values.len(), 2);
        let mut atoms = Vec::new();
        values[1]
            .try_for_each_atom(|atom| {
                atoms.push(atom.as_str().to_owned());
                Ok::<_, core::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(atoms, ["tuple"]);
    }
}
