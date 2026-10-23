//! Typed calls from Rust into BEAM modules.
//!
//! `#[beam_module]` turns body-less Rust declarations into typed calls to BEAM
//! module/function/arity targets. Plain imports generate blocking and async
//! isolated calls. `#[import(process)]` uses an exclusive Async, Thread, Fiber
//! or service initialization context and keeps the original PID. Every wrapper
//! returns `Result<T, ImportError>` because the boundary can fail even when the
//! target's success value is otherwise infallible.
//!
//! This module is the runtime the generated code lands on:
//!
//! - [`BeamImportRegistration`]: the compile-time target record
//!   each import emits as a `static` and submits to an [`inventory`] set, so the
//!   whole registered import surface is walkable at boot without a global mutex
//!   or an init call.
//! - [`BlockingImportHost`], [`AsyncImportHost`], and [`FiberImportHost`] are
//!   the execution-specific seams used by generated
//!   wrappers. Applications pass a public host such as `Node` or `Fiber`;
//!   process imports take an exclusive native process context. Applications
//!   do not implement these term-level traits.
//! - [`NativeImportState`]: one VM's boot/reload diagnostics and strict-mode
//!   posture. The link-time registration inventory remains process-wide and
//!   immutable; mutable validation results never do.

use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::{
    BeamException, ConvError, DecodeCursor, DecodeCursorProgress, DecodeEvent, ExceptionClass,
};
use crate::{
    Decode, DecodeProgress, DecodeSkipState, EncodeRecipe, EncodeSource, OwnedDecodeRejection,
    OwnedDecodeSession, OwnedTerm,
};

/// Why a typed import did not produce its value.
///
/// This type describes the call boundary, not an application's reply protocol.
/// A BEAM function that returns tagged success and error tuples should decode
/// those tuples into a Rust enum; see [`macro@crate::beam_module`].
#[derive(Debug)]
pub enum ImportError {
    /// The target `M:F/A` does not exist: a stale reload dropped the export,
    /// or it was never exported. Surfaces the BEAM `undef` shape.
    Undef {
        /// Target module.
        module: String,
        /// Target function.
        function: String,
        /// Target arity.
        arity: u32,
    },
    /// The imported MFA raised. Class, reason, and stacktrace are preserved as
    /// BEAM values rather than flattened into a diagnostic string.
    Raised(BeamException),
    /// The caller-supplied timeout elapsed before a reply arrived.
    Timeout,
    /// The selected process context belongs to a runtime without a BEAM
    /// engine, so it cannot execute an imported MFA.
    Unavailable,
    /// A selected argument could not be sealed into a destination-owned
    /// encoding recipe.
    EncodingUnavailable,
    /// The reply arrived but did not match the requested Rust type. The exact
    /// source remains available for inspection or retry.
    Decode {
        /// Exact reply source, available for inspection or another decode.
        source: OwnedTerm,
        /// Typed shape or value-conversion error.
        error: ConvError,
    },
    /// The source cursor could not safely project the exact reply.
    DecodeRejected {
        /// Exact reply source, retained after cursor refusal.
        source: OwnedTerm,
        /// Projection or storage refusal from the checked source cursor.
        rejection: OwnedDecodeRejection,
    },
    /// The call could not be dispatched onto the VM.
    Dispatch {
        /// The runtime's dispatch error.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The VM stopped before the imported call completed.
    VmStopped,
    /// The runtime returned a reply with an invalid transport shape. The
    /// complete unexpected reply is retained for inspection.
    InvalidReply(OwnedTerm),
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Undef {
                module,
                function,
                arity,
            } => write!(f, "undef: {module}:{function}/{arity} is not exported"),
            Self::Raised(exception) => write!(f, "import raised {exception}"),
            Self::Timeout => f.write_str("import timed out"),
            Self::Unavailable => f.write_str(
                "import requires a BEAM-enabled runtime; this build selected \
                 `native-processes` without the default `beam` feature on \
                 `dreamvm-native`",
            ),
            Self::EncodingUnavailable => {
                f.write_str("import argument encoding could not be prepared")
            }
            Self::Decode { error, .. } => write!(f, "import reply decode failed: {error}"),
            Self::DecodeRejected { rejection, .. } => {
                write!(f, "import reply could not be projected: {rejection:?}")
            }
            Self::Dispatch { source } => write!(f, "import dispatch failed: {source}"),
            Self::VmStopped => f.write_str("VM stopped before import completed"),
            Self::InvalidReply(reply) => write!(f, "invalid import reply: {reply:?}"),
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Raised(exception) => Some(exception),
            Self::Decode { error, .. } => Some(error),
            Self::Dispatch { source } => Some(source.as_ref()),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// BeamImportRegistration + the inventory set
// ---------------------------------------------------------------------------

/// The compile-time MFA registration of one import.
///
/// The `#[import]` macro emits one private static referenced by its wrapper and
/// submits a copy to [`inventory`]. Boot and reload validation walk the
/// registered surface without an init call. Execution mode belongs to the
/// generated wrapper and its exclusive context, not this target record.
///
/// `module` / `function` are the atoms the BEAM side is addressed by, minted
/// host-side (never from decoded input).
#[derive(Debug, Clone, Copy)]
pub struct BeamImportRegistration {
    /// The target module: `"Elixir.Skutter.Rules"` or a lowercase Erlang atom.
    pub module: &'static str,
    /// The target function name.
    pub function: &'static str,
    /// The target arity.
    pub arity: u32,
}

inventory::collect!(BeamImportRegistration);

/// Iterate every registered import (`#[beam_module]` / `#[import]`), in
/// unspecified order. The walk boot / reload validation and `native_info`
/// introspection run over.
pub fn registered_imports() -> impl Iterator<Item = &'static BeamImportRegistration> {
    inventory::iter::<BeamImportRegistration>.into_iter()
}

// ---------------------------------------------------------------------------
// Import hosts -- execution-mode-specific invoke seams
// ---------------------------------------------------------------------------

/// Generated argument owner for a process import.
///
/// Encoding borrows every field before its independent retirement. An unused
/// owner also contains field destructors without submitting a process effect.
#[doc(hidden)]
pub trait ProcessImportArguments: crate::Encode {
    /// Retire all original fields, retaining the first destructor incident.
    fn retire(self) -> std::thread::Result<()>;
}

/// Retire an unused generated field or a later destructor incident.
#[doc(hidden)]
pub fn retire_process_import_value<T>(value: T) {
    if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value))) {
        crate::encode::contain_selected_encode_panic(incident);
    }
}

/// Refusal from sealing original-process arguments outside an execution loan.
#[doc(hidden)]
pub enum ProcessImportPreparationError {
    /// This runtime has no BEAM execution provider.
    Unavailable,
    /// The argument encoder cannot represent its input.
    Arguments,
    /// Original recipe storage could not admit the arguments.
    Resources,
    /// The original encoder or independent source retirement panicked.
    Incident(Box<dyn std::any::Any + Send>),
}

/// Seal borrowed inputs and retire each source before any process suspension.
/// A missing domain reports unavailable after retiring the original inputs.
///
/// # Panics
///
/// Panics if successful internal sealing loses its original recipe.
#[doc(hidden)]
pub fn prepare_process_import_arguments<A: ProcessImportArguments>(
    source: A,
    domain: Option<&dreamvm_term::VmIdentityDomain>,
) -> Result<crate::EncodeRecipeTransfer, ProcessImportPreparationError> {
    use ProcessImportPreparationError as Failure;
    let (recipe, roles, rejection, mut incident) = match domain {
        Some(domain) => match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::EncodeRecipe::try_from_borrowed_in(&source, domain)
        })) {
            Ok(Ok(recipe)) => (Some(recipe), Vec::new(), None, None),
            Ok(Err(failure)) => {
                let (roles, rejection, incident) = failure.into_parts();
                let rejection = rejection.map(|failure| match failure {
                    crate::EncodeRejection::Storage
                    | crate::EncodeRejection::Plan(
                        dreamvm_term::RegionSetTermBuildRejection::Allocation
                        | dreamvm_term::RegionSetTermBuildRejection::Capacity,
                    ) => Failure::Resources,
                    _ => Failure::Arguments,
                });
                (None, roles, rejection, incident)
            }
            Err(incident) => (None, Vec::new(), None, Some(incident)),
        },
        None => (None, Vec::new(), Some(Failure::Unavailable), None),
    };
    let retirement =
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| source.retire())) {
            Ok(retirement) => retirement,
            Err(incident) => Err(incident),
        };
    for retirement in std::iter::once(retirement).chain(
        roles
            .into_iter()
            .map(|role| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(role)))),
    ) {
        if let Err(later) = retirement {
            if incident.is_none() {
                incident = Some(later);
            } else {
                retire_process_import_value(later);
            }
        }
    }
    if let Some(incident) = incident {
        if let Some(recipe) = recipe {
            drop(PreparedProcessImport::new(recipe.into_transfer()));
        }
        return Err(Failure::Incident(incident));
    }
    if let Some(rejection) = rejection {
        return Err(rejection);
    }
    Ok(recipe
        .expect("successful original argument encoding retains its recipe")
        .into_transfer())
}

/// Exact prepared import custody before its execution future is polled.
#[doc(hidden)]
pub struct PreparedProcessImport(Option<crate::EncodeRecipeTransfer>);

impl PreparedProcessImport {
    /// Retain the original recipe without granting an execution scope.
    pub fn new(recipe: crate::EncodeRecipeTransfer) -> Self {
        Self(Some(recipe))
    }

    /// Move the original recipe into the existing endpoint exactly once.
    ///
    /// # Panics
    ///
    /// Panics if the internal move-only recipe custody is missing.
    pub fn into_recipe(mut self) -> crate::EncodeRecipeTransfer {
        self.0.take().expect("one original prepared process import")
    }
}

impl Drop for PreparedProcessImport {
    fn drop(&mut self) {
        if let Some(recipe) = self.0.take() {
            let (roles, plan) = recipe.restore().into_parts();
            for role in roles {
                retire_process_import_value(role);
            }
            retire_process_import_value(plan);
        }
    }
}

/// One typed call prepared in an exclusive original-process context.
///
/// A serialized service consumes this value in its state-aware Apply action.
/// Preparation retains no borrowed callback context. Dropping an unused call
/// releases its arguments without executing BEAM.
pub struct ProcessImport<T> {
    registration: &'static BeamImportRegistration,
    arguments: PreparedProcessImport,
    result: std::marker::PhantomData<fn() -> T>,
}

impl<T> ProcessImport<T> {
    /// Retain the generated target and its original argument recipe.
    #[doc(hidden)]
    pub fn new(
        registration: &'static BeamImportRegistration,
        arguments: crate::EncodeRecipeTransfer,
    ) -> Self {
        Self {
            registration,
            arguments: PreparedProcessImport::new(arguments),
            result: std::marker::PhantomData,
        }
    }

    /// Transfer the exact original recipe into its existing Apply action.
    #[doc(hidden)]
    pub fn into_parts(self) -> (&'static BeamImportRegistration, crate::EncodeRecipeTransfer) {
        (self.registration, self.arguments.into_recipe())
    }
}

/// Exclusive preparation endpoint shared by generated process imports.
#[doc(hidden)]
pub trait PrepareProcessImportHost {
    /// Seal and retire borrowed arguments before returning their owned recipe.
    fn prepare_process_import<A: ProcessImportArguments>(
        &mut self,
        reg: &BeamImportRegistration,
        arguments: A,
    ) -> Result<crate::EncodeRecipeTransfer, ImportError>;
}

/// Exclusive asynchronous process endpoint used by generated process imports.
#[doc(hidden)]
pub trait AsyncProcessImportHost: PrepareProcessImportHost + Send {
    /// Invoke the original process with its already sealed argument list.
    fn invoke_process_import(
        &mut self,
        reg: &'static BeamImportRegistration,
        arguments: crate::EncodeRecipeTransfer,
    ) -> impl Future<Output = Result<OwnedTerm, ImportError>> + Send + '_;
}

/// Exclusive thread endpoint used by generated process imports.
#[doc(hidden)]
pub trait BlockingProcessImportHost: PrepareProcessImportHost {
    /// Invoke the original process on its original OS thread.
    fn invoke_process_import(
        &mut self,
        reg: &BeamImportRegistration,
        arguments: crate::EncodeRecipeTransfer,
    ) -> Result<OwnedTerm, ImportError>;
}

/// Exclusive cooperative endpoint used by generated process imports.
#[doc(hidden)]
pub trait FiberProcessImportHost: PrepareProcessImportHost {
    /// Park and resume the original coroutine through its process apply.
    fn invoke_process_import(
        &mut self,
        reg: &BeamImportRegistration,
        arguments: crate::EncodeRecipeTransfer,
    ) -> Result<OwnedTerm, ImportError>;
}

/// Decode an original-process import result using the existing owned decoder.
#[doc(hidden)]
pub fn decode_process_import<T: Decode>(source: OwnedTerm) -> Result<T, ImportError> {
    decode_owned(source)
}

/// The blocking, isolated-eval seam used by generated plain imports.
///
/// This is a generated-code implementation detail. Application code calls the
/// typed wrapper with a `Node`; it does not implement this trait.
#[doc(hidden)]
pub trait BlockingImportHost {
    /// Run one selected isolated import from Send-safe typed sources.
    fn invoke_import(
        &self,
        reg: &BeamImportRegistration,
        args: Vec<EncodeSource>,
        timeout: Duration,
    ) -> Result<OwnedTerm, ImportError>;
}

/// The asynchronous, isolated-eval seam used by generated `*_async` wrappers.
#[doc(hidden)]
pub trait AsyncImportHost {
    /// Run one selected isolated import from Send-safe typed sources.
    fn invoke_import_async(
        &self,
        reg: &'static BeamImportRegistration,
        args: Vec<EncodeSource>,
        timeout: Duration,
    ) -> impl Future<Output = Result<OwnedTerm, ImportError>> + Send + '_;
}

/// The scheduler-fiber isolated-eval seam used by generated `*_fiber`
/// wrappers.
#[doc(hidden)]
pub trait FiberImportHost {
    /// Run one selected isolated import from destination-owned recipes.
    fn invoke_import_fiber(
        &mut self,
        reg: &BeamImportRegistration,
        args: Vec<EncodeRecipe>,
        timeout: Duration,
    ) -> Result<OwnedTerm, ImportError>;
}

/// Invoke a selected blocking import and decode its exact owned result.
#[doc(hidden)]
pub fn invoke_and_decode<T: Decode, H: BlockingImportHost>(
    host: &H,
    reg: &BeamImportRegistration,
    args: Vec<EncodeSource>,
    timeout: Duration,
) -> Result<T, ImportError> {
    let outcome = host.invoke_import(reg, args, timeout)?;
    decode_owned(outcome)
}

/// Invoke a selected asynchronous import and decode its exact owned result.
#[doc(hidden)]
pub async fn invoke_and_decode_async<T: Decode, H: AsyncImportHost>(
    host: &H,
    reg: &'static BeamImportRegistration,
    args: Vec<EncodeSource>,
    timeout: Duration,
) -> Result<T, ImportError> {
    let outcome = host.invoke_import_async(reg, args, timeout).await?;
    decode_owned(outcome)
}

/// Invoke a selected fiber import and decode its exact owned result.
#[doc(hidden)]
pub fn invoke_and_decode_fiber<T: Decode, H: FiberImportHost>(
    host: &mut H,
    reg: &BeamImportRegistration,
    args: Vec<EncodeRecipe>,
    timeout: Duration,
) -> Result<T, ImportError> {
    let outcome = host.invoke_import_fiber(reg, args, timeout)?;
    decode_owned(outcome)
}

fn decode_owned<T: Decode>(source: OwnedTerm) -> Result<T, ImportError> {
    match OwnedDecodeSession::<T>::drive(source, 256) {
        Ok((source, value)) => {
            drop(source);
            Ok(value)
        }
        Err((source, rejection)) => Err(match rejection {
            OwnedDecodeRejection::Typed(error) => ImportError::Decode { source, error },
            rejection => ImportError::DecodeRejected { source, rejection },
        }),
    }
}

struct IsUndef(bool);

impl Decode for IsUndef {
    type State = ();

    fn begin_decode() -> Self::State {}

    fn resume_decode(
        _state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        let progress = cursor.next(false);
        match progress {
            DecodeCursorProgress::Pending { work_charged } => {
                return DecodeProgress::Pending { work_charged };
            }
            DecodeCursorProgress::NeedCapacity {
                work_charged,
                required,
            } => {
                return DecodeProgress::NeedCursorCapacity {
                    work_charged,
                    required,
                };
            }
            DecodeCursorProgress::Failed {
                rejection,
                work_charged,
            } => {
                return DecodeProgress::Rejected {
                    rejection,
                    work_charged,
                };
            }
            DecodeCursorProgress::Ready { work_charged } => {
                return DecodeProgress::Rejected {
                    rejection: OwnedDecodeRejection::Projection,
                    work_charged,
                };
            }
            DecodeCursorProgress::Value { .. } => {}
        }
        let value = matches!(
            cursor.current().map(|value| value.event()),
            Some(DecodeEvent::Atom(atom)) if atom.as_str() == "undef"
        );
        cursor.consume();
        DecodeProgress::Ready {
            value: Self(value),
            work_charged: 1,
        }
    }
}

#[derive(Default)]
struct FirstFrameDecodeState {
    phase: u8,
    after_skip: u8,
    skip: Option<DecodeSkipState>,
    list_depth: u32,
    list_count: u32,
    frame: FirstFrame,
}

#[derive(Default)]
struct FirstFrame {
    module: Option<erly_symbols::Atom>,
    function: Option<erly_symbols::Atom>,
    arity: Option<u32>,
}

impl Decode for FirstFrame {
    type State = FirstFrameDecodeState;

    fn begin_decode() -> Self::State {
        FirstFrameDecodeState::default()
    }

    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
        work_budget: usize,
    ) -> DecodeProgress<Self> {
        if work_budget == 0 || state.phase == 9 {
            return DecodeProgress::Pending { work_charged: 0 };
        }
        let mut charged = 0;
        while charged < work_budget {
            if state.phase == 20 {
                let skip = state.skip.get_or_insert_with(DecodeSkipState::default);
                match cursor.skip_value(skip, work_budget - charged) {
                    DecodeCursorProgress::Ready { work_charged } => {
                        charged += work_charged;
                        state.skip = None;
                        state.phase = state.after_skip;
                        if state.phase == 9 {
                            return finish_first_frame(state, charged);
                        }
                    }
                    DecodeCursorProgress::Pending { work_charged } => {
                        return DecodeProgress::Pending {
                            work_charged: charged + work_charged,
                        };
                    }
                    DecodeCursorProgress::NeedCapacity {
                        work_charged,
                        required,
                    } => {
                        return DecodeProgress::NeedCursorCapacity {
                            work_charged: charged + work_charged,
                            required,
                        };
                    }
                    DecodeCursorProgress::Failed {
                        rejection,
                        work_charged,
                    } => {
                        return DecodeProgress::Rejected {
                            rejection,
                            work_charged: charged + work_charged,
                        };
                    }
                    DecodeCursorProgress::Value { .. } => unreachable!("skip consumes one value"),
                }
                continue;
            }

            let progress = cursor.next(false);
            match progress {
                DecodeCursorProgress::Pending { work_charged } => {
                    return DecodeProgress::Pending {
                        work_charged: charged + work_charged,
                    };
                }
                DecodeCursorProgress::NeedCapacity {
                    work_charged,
                    required,
                } => {
                    return DecodeProgress::NeedCursorCapacity {
                        work_charged: charged + work_charged,
                        required,
                    };
                }
                DecodeCursorProgress::Failed {
                    rejection,
                    work_charged,
                } => {
                    return DecodeProgress::Rejected {
                        rejection,
                        work_charged: charged + work_charged,
                    };
                }
                DecodeCursorProgress::Ready { work_charged } => {
                    return DecodeProgress::Rejected {
                        rejection: OwnedDecodeRejection::Projection,
                        work_charged: charged + work_charged,
                    };
                }
                DecodeCursorProgress::Value { .. } => {}
            }
            let event = cursor.current().expect("first-frame event").event();
            match state.phase {
                0 => match event {
                    DecodeEvent::BeginCons => {
                        cursor.consume();
                        state.phase = 1;
                        charged += 1;
                    }
                    _ => {
                        cursor.consume();
                        return finish_first_frame(state, charged + 1);
                    }
                },
                1 => match event {
                    DecodeEvent::BeginTuple { arity } if *arity >= 3 => {
                        cursor.consume();
                        state.phase = 2;
                        charged += 1;
                    }
                    _ => {
                        cursor.consume();
                        return finish_first_frame(state, charged + 1);
                    }
                },
                2 | 3 => match event {
                    DecodeEvent::Atom(atom) => {
                        let atom = atom.clone();
                        cursor.consume();
                        if state.phase == 2 {
                            state.frame.module = Some(atom);
                        } else {
                            state.frame.function = Some(atom);
                        }
                        state.phase += 1;
                        charged += 1;
                    }
                    _ => {
                        charged += 1;
                        state.after_skip = state.phase + 1;
                        state.phase = 20;
                    }
                },
                4 => match event {
                    DecodeEvent::Small(value) => {
                        state.frame.arity = u32::try_from(*value).ok();
                        cursor.consume();
                        return finish_first_frame(state, charged + 1);
                    }
                    DecodeEvent::Nil => {
                        state.frame.arity = Some(0);
                        cursor.consume();
                        return finish_first_frame(state, charged + 1);
                    }
                    DecodeEvent::BeginCons => {
                        cursor.consume();
                        state.list_depth = 1;
                        state.list_count = 1;
                        state.phase = 5;
                        charged += 1;
                    }
                    _ => {
                        charged += 1;
                        state.after_skip = 9;
                        state.phase = 20;
                    }
                },
                5 => match cursor.skip_value(
                    state.skip.get_or_insert_with(DecodeSkipState::default),
                    work_budget - charged,
                ) {
                    DecodeCursorProgress::Ready { work_charged } => {
                        charged += work_charged;
                        state.skip = None;
                        state.phase = 6;
                    }
                    DecodeCursorProgress::Pending { work_charged } => {
                        return DecodeProgress::Pending {
                            work_charged: charged + work_charged,
                        };
                    }
                    DecodeCursorProgress::NeedCapacity {
                        work_charged,
                        required,
                    } => {
                        return DecodeProgress::NeedCursorCapacity {
                            work_charged: charged + work_charged,
                            required,
                        };
                    }
                    DecodeCursorProgress::Failed {
                        rejection,
                        work_charged,
                    } => {
                        return DecodeProgress::Rejected {
                            rejection,
                            work_charged: charged + work_charged,
                        };
                    }
                    DecodeCursorProgress::Value { .. } => unreachable!("skip consumes one value"),
                },
                6 => match event {
                    DecodeEvent::BeginCons => {
                        let Some(depth) = state.list_depth.checked_add(1) else {
                            return finish_first_frame(state, charged);
                        };
                        let Some(count) = state.list_count.checked_add(1) else {
                            return finish_first_frame(state, charged);
                        };
                        state.list_depth = depth;
                        state.list_count = count;
                        cursor.consume();
                        state.phase = 5;
                        charged += 1;
                    }
                    DecodeEvent::Nil => {
                        cursor.consume();
                        state.phase = 7;
                        charged += 1;
                    }
                    _ => return finish_first_frame(state, charged),
                },
                7 => match event {
                    DecodeEvent::End => {
                        cursor.consume();
                        state.list_depth -= 1;
                        charged += 1;
                        if state.list_depth == 0 {
                            state.frame.arity = Some(state.list_count);
                            return finish_first_frame(state, charged);
                        }
                    }
                    _ => return finish_first_frame(state, charged),
                },
                _ => unreachable!("first-frame decoder phase is constructed internally"),
            }
        }
        DecodeProgress::Pending {
            work_charged: charged,
        }
    }
}

fn finish_first_frame(
    state: &mut FirstFrameDecodeState,
    work_charged: usize,
) -> DecodeProgress<FirstFrame> {
    state.phase = 9;
    DecodeProgress::Ready {
        value: std::mem::take(&mut state.frame),
        work_charged,
    }
}

fn decode_shape<T: Decode>(source: OwnedTerm) -> (OwnedTerm, Option<T>) {
    match OwnedDecodeSession::<T>::drive(source, 256) {
        Ok((source, value)) => (source, Some(value)),
        Err((source, _)) => (source, None),
    }
}

/// Classify one selected raised import while preserving both exact owners.
#[doc(hidden)]
pub fn raised_import_error(exception: BeamException, reg: &BeamImportRegistration) -> ImportError {
    let BeamException {
        class,
        reason,
        stacktrace,
    } = exception;
    let (reason, is_undef) = decode_shape::<IsUndef>(reason);
    let (stacktrace, frame) = decode_shape::<FirstFrame>(stacktrace);
    let names_target = class == ExceptionClass::Error
        && is_undef.is_some_and(|value| value.0)
        && frame.is_some_and(|frame| {
            frame
                .module
                .as_ref()
                .is_some_and(|atom| atom.as_str() == reg.module)
                && frame
                    .function
                    .as_ref()
                    .is_some_and(|atom| atom.as_str() == reg.function)
                && frame.arity == Some(reg.arity)
        });
    if names_target {
        drop(reason);
        drop(stacktrace);
        ImportError::Undef {
            module: reg.module.to_string(),
            function: reg.function.to_string(),
            arity: reg.arity,
        }
    } else {
        ImportError::Raised(BeamException {
            class,
            reason,
            stacktrace,
        })
    }
}

// ---------------------------------------------------------------------------
// Boot + reload validation
// ---------------------------------------------------------------------------

/// Whether an import's target `M:F/A` is currently satisfiable, as reported by
/// the caller's export oracle (the code server).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportTargetStatus {
    /// The module is loaded and exports `F/A`. The import is satisfied.
    Ok,
    /// The module is loaded but does not export `F/A` (absent or wrong arity).
    /// This fails boot and identifies a target removed by a later reload.
    MissingExport,
    /// The module is not loaded yet. Not an error at boot (OTP validates lazily
    /// at first load); warn and re-check when the module lands.
    ModuleNotLoaded,
}

/// The outcome of [`NativeImportState::validate_registered_imports`].
#[derive(Debug, Default, Clone)]
pub struct ImportBootReport {
    /// Imports whose module is loaded but whose `F/A` is missing. A non-empty
    /// list fails boot with every missing export reported together.
    pub missing: Vec<&'static BeamImportRegistration>,
    /// Imports whose module is not loaded yet: warn, and validate at first load.
    pub deferred: Vec<&'static BeamImportRegistration>,
}

/// A strict import-validation failure for one module load.
///
/// The attempted module generation is not made visible. `missing` names every
/// linked Rust import that generation would break, giving loaders enough
/// structure to render an actionable error or build a BEAM error term.
#[derive(Debug, Clone)]
pub struct StrictImportViolation {
    /// Module whose attempted generation failed validation.
    pub module: String,
    /// Imported exports absent from the attempted generation.
    pub missing: Vec<&'static BeamImportRegistration>,
}

impl std::fmt::Display for StrictImportViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "strict native import validation rejected {}: ",
            self.module
        )?;
        for (index, reg) in self.missing.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{}:{}/{}", reg.module, reg.function, reg.arity)?;
        }
        Ok(())
    }
}

impl std::error::Error for StrictImportViolation {}

/// Mutable native-import diagnostics owned by one VM.
///
/// Registration records are immutable link-time inventory entries. This state
/// stores only the VM-dependent result of checking those records against one
/// code server, plus that VM's strict reload posture.
pub struct NativeImportState {
    dangling: Mutex<Vec<&'static BeamImportRegistration>>,
    strict: AtomicBool,
}

impl NativeImportState {
    /// Construct empty diagnostics with an explicit strict-mode posture.
    pub fn new(strict: bool) -> Self {
        Self {
            dangling: Mutex::new(Vec::new()),
            strict: AtomicBool::new(strict),
        }
    }

    /// Validate every linked import against this VM's export oracle.
    ///
    /// # Panics
    ///
    /// Panics if the internal `dangling` mutex is poisoned, i.e. another
    /// thread holding it panicked earlier. This method never panics while
    /// holding the lock itself.
    pub fn validate_registered_imports(
        &self,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> ImportBootReport {
        self.validate_imports(registered_imports(), oracle)
    }

    fn validate_imports(
        &self,
        registrations: impl IntoIterator<Item = &'static BeamImportRegistration>,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> ImportBootReport {
        let mut report = ImportBootReport::default();
        let mut dangling = Vec::new();
        for reg in registrations {
            match oracle(reg.module, reg.function, reg.arity) {
                ImportTargetStatus::Ok => {}
                ImportTargetStatus::MissingExport => {
                    report.missing.push(reg);
                    dangling.push(reg);
                }
                ImportTargetStatus::ModuleNotLoaded => report.deferred.push(reg),
            }
        }
        *self.dangling.lock().expect("native import state poisoned") = dangling;
        report
    }

    /// Revalidate imports targeting `module` and update this VM's diagnostics.
    pub fn revalidate_module(
        &self,
        module: &str,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> Vec<&'static BeamImportRegistration> {
        let now_dangling = missing_for_module(module, oracle);
        self.replace_module_diagnostics(module, &now_dangling);
        now_dangling
    }

    /// Validate an attempted module generation under this VM's strict posture.
    ///
    /// Strict rejection leaves existing diagnostics unchanged because the old
    /// generation remains active. Warn-mode accepts the generation and updates
    /// diagnostics to describe it.
    ///
    /// # Errors
    ///
    /// Returns `Err(StrictImportViolation)` when [`Self::strict_imports`] is
    /// `true` and `oracle` reports at least one import registered against
    /// `module` as [`ImportTargetStatus::MissingExport`]; the violation
    /// lists every such import. In warn mode (`strict_imports() == false`)
    /// this never errors, even when imports are missing.
    pub fn validate_module_reload(
        &self,
        module: &str,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> Result<Vec<&'static BeamImportRegistration>, StrictImportViolation> {
        let now_dangling = self.check_module_reload(module, oracle)?;
        self.record_module_reload(module, &now_dangling);
        Ok(now_dangling)
    }

    /// Check an attempted generation without changing diagnostics.
    ///
    /// Batch loaders use this for every member before committing any member,
    /// then call [`Self::record_module_reload`] after the batch is accepted.
    ///
    /// # Errors
    ///
    /// Returns `Err(StrictImportViolation)` when [`Self::strict_imports`] is
    /// `true` and `oracle` reports at least one import registered against
    /// `module` as [`ImportTargetStatus::MissingExport`]; the violation
    /// lists every such import. In warn mode this never errors.
    pub fn check_module_reload(
        &self,
        module: &str,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> Result<Vec<&'static BeamImportRegistration>, StrictImportViolation> {
        let now_dangling = missing_for_module(module, oracle);
        if self.strict_imports() && !now_dangling.is_empty() {
            return Err(StrictImportViolation {
                module: module.to_owned(),
                missing: now_dangling,
            });
        }
        Ok(now_dangling)
    }

    /// Record diagnostics for a generation already accepted by a batch load.
    pub fn record_module_reload(
        &self,
        module: &str,
        now_dangling: &[&'static BeamImportRegistration],
    ) {
        self.replace_module_diagnostics(module, now_dangling);
    }

    /// Imports currently missing from loaded modules in this VM.
    ///
    /// # Panics
    ///
    /// Panics if the internal `dangling` mutex is poisoned, i.e. another
    /// thread holding it panicked earlier. This method never panics while
    /// holding the lock itself.
    pub fn dangling_imports(&self) -> Vec<&'static BeamImportRegistration> {
        self.dangling
            .lock()
            .expect("native import state poisoned")
            .clone()
    }

    /// Copy this VM's dangling registrations for a diagnostic observation.
    ///
    /// # Errors
    /// Returns an allocation refusal before copying any registration when the
    /// complete snapshot cannot be admitted.
    ///
    /// # Panics
    ///
    /// Panics if this VM's native import publication lock is poisoned.
    pub fn try_dangling_imports(
        &self,
    ) -> Result<Vec<&'static BeamImportRegistration>, std::collections::TryReserveError> {
        let dangling = self.dangling.lock().expect("native import state poisoned");
        let mut snapshot = Vec::new();
        snapshot.try_reserve_exact(dangling.len())?;
        snapshot.extend(dangling.iter().copied());
        Ok(snapshot)
    }

    /// Set this VM's strict reload posture.
    pub fn set_strict_imports(&self, on: bool) {
        self.strict.store(on, Ordering::Relaxed);
    }

    /// Whether this VM refuses a module generation that breaks a linked import.
    pub fn strict_imports(&self) -> bool {
        self.strict.load(Ordering::Relaxed)
    }

    fn replace_module_diagnostics(
        &self,
        module: &str,
        now_dangling: &[&'static BeamImportRegistration],
    ) {
        let mut table = self.dangling.lock().expect("native import state poisoned");
        table.retain(|reg| reg.module != module);
        table.extend(now_dangling.iter().copied());
    }
}

impl Default for NativeImportState {
    fn default() -> Self {
        Self::new(false)
    }
}

impl ImportBootReport {
    /// Whether boot should fail: at least one target in a loaded module is
    /// missing.
    pub fn should_fail_boot(&self) -> bool {
        !self.missing.is_empty()
    }
}

/// Validate every registered import against `oracle` at boot (existence +
/// arity). `oracle(module, function, arity)` reports the target's current
/// status; the caller (which owns the code server) supplies it so this layer
/// needs no upward dependency.
///
/// A `missing` (loaded-but-absent) target populates the dangling table AND the
/// report's `missing` list (boot fails); a `deferred` (module-not-loaded) target
/// is warned and re-checked at its first load. On return the dangling table
/// reflects exactly the loaded-but-missing set.
fn missing_for_module(
    module: &str,
    oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
) -> Vec<&'static BeamImportRegistration> {
    let mut now_dangling = Vec::new();
    for reg in registered_imports() {
        if reg.module != module {
            continue;
        }
        let missing = matches!(
            oracle(reg.module, reg.function, reg.arity),
            ImportTargetStatus::MissingExport
        );
        if missing {
            now_dangling.push(reg);
        }
    }
    now_dangling
}

#[cfg(test)]
mod tests {
    use super::*;

    // A hand-built registration set standing in for what the macro submits, so
    // the validator logic is testable without a compiled `#[beam_module]`.
    const RULES_POLICY: BeamImportRegistration = BeamImportRegistration {
        module: "Elixir.Skutter.Rules",
        function: "corridor_policy",
        arity: 1,
    };
    const RULES_SPEED: BeamImportRegistration = BeamImportRegistration {
        module: "Elixir.Skutter.Rules",
        function: "speed_limit",
        arity: 1,
    };
    const ARITH_ADD: BeamImportRegistration = BeamImportRegistration {
        module: "arith",
        function: "add",
        arity: 2,
    };

    fn set() -> Vec<&'static BeamImportRegistration> {
        vec![&RULES_POLICY, &RULES_SPEED, &ARITH_ADD]
    }

    fn validate(
        regs: Vec<&'static BeamImportRegistration>,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> ImportBootReport {
        NativeImportState::new(false).validate_imports(regs, oracle)
    }

    #[test]
    fn boot_passes_when_every_target_is_exported() {
        let report = validate(set(), |_, _, _| ImportTargetStatus::Ok);
        assert!(!report.should_fail_boot());
        assert!(report.missing.is_empty());
        assert!(report.deferred.is_empty());
    }

    #[test]
    fn boot_fails_on_a_loaded_but_missing_target() {
        // `Elixir.Skutter.Rules` is loaded but dropped `corridor_policy/1`.
        let report = validate(set(), |m, f, a| match (m, f, a) {
            ("Elixir.Skutter.Rules", "corridor_policy", 1) => ImportTargetStatus::MissingExport,
            _ => ImportTargetStatus::Ok,
        });
        assert!(
            report.should_fail_boot(),
            "a loaded-but-missing target must fail boot"
        );
        assert_eq!(report.missing.len(), 1);
        assert_eq!(report.missing[0].function, "corridor_policy");
    }

    #[test]
    fn boot_validation_replaces_the_dangling_table() {
        let state = NativeImportState::new(false);
        let missing = |_: &str, _: &str, _: u32| ImportTargetStatus::MissingExport;
        state.validate_imports(set(), missing);
        assert_eq!(state.dangling_imports().len(), 3);
        state.validate_imports(set(), |_, _, _| ImportTargetStatus::Ok);
        assert!(state.dangling_imports().is_empty());
    }

    #[test]
    fn boot_defers_a_not_yet_loaded_module() {
        // `arith` is not loaded yet, so validation is deferred rather than failed.
        let report = validate(set(), |m, _, _| {
            if m == "arith" {
                ImportTargetStatus::ModuleNotLoaded
            } else {
                ImportTargetStatus::Ok
            }
        });
        assert!(!report.should_fail_boot());
        assert_eq!(report.deferred.len(), 1);
        assert_eq!(report.deferred[0].module, "arith");
    }

    #[test]
    fn wrong_arity_is_a_missing_export() {
        // The oracle keys on arity, so a wrong-arity target is MissingExport.
        let report = validate(vec![&ARITH_ADD], |_, _, a| {
            if a == 2 {
                ImportTargetStatus::MissingExport
            } else {
                ImportTargetStatus::Ok
            }
        });
        assert!(report.should_fail_boot());
    }

    #[test]
    fn dangling_table_round_trips_add_and_clear() {
        let state = NativeImportState::new(false);
        state.replace_module_diagnostics(RULES_POLICY.module, &[&RULES_POLICY]);
        assert_eq!(state.dangling_imports().len(), 1);
        assert_eq!(state.dangling_imports()[0].function, "corridor_policy");
        state.replace_module_diagnostics(RULES_POLICY.module, &[]);
        assert!(state.dangling_imports().is_empty());
    }

    #[test]
    fn strict_flag_toggles() {
        let state = NativeImportState::new(false);
        state.set_strict_imports(true);
        assert!(state.strict_imports());
        state.set_strict_imports(false);
        assert!(!state.strict_imports());
    }
}
