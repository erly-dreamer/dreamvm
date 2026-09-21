#![warn(missing_docs)]

//! BEAM exceptions and the control values shared across native dispatch.
//!
//! [`Exception`] carries an `error`, `exit`, or `throw` reason through the
//! interpreter. Default execution uses `OffHeapException` when an exception
//! crosses a process-heap boundary; selected execution uses `OwnedException`.
//! The crate also defines the internal [`NativeOutcome`] dispatch protocol and
//! the continuation data shared by the BIF, process, interpreter, and
//! scheduler crates.
//!
//! # Example
//!
//! ```
//! use dreamvm_error::{Class, Exception};
//!
//! let exception = Exception::badarg();
//! assert_eq!(exception.class, Class::Error);
//! assert_eq!(exception.flags.reason_code_index(), 3);
//! ```
//!
//! # Background
//!
//! A BEAM process raises one of three exception classes: `error` for
//! programming faults, `exit` for explicit termination, and `throw` for
//! non-local control flow. Each carries a reason term and, for `error`, a
//! stack trace. OTP packs the class, flags, and a prebuilt reason-code index
//! into a single `freason` integer on the process struct. The named
//! constructors here reproduce both the reason shape and that index, so a
//! caught exception is indistinguishable from one OTP raised itself.
//!
//! # Main types
//!
//! - [`Exception`] is the process-local raised value: class, `freason` flags,
//!   reason term, and stack trace.
//! - `OffHeapException` owns a detached copy for default cross-thread transfer;
//!   `OwnedException` is the selected move-only transfer form.
//! - [`Class`], [`ExceptionFlags`], [`StackTrace`], [`StackFrame`], and
//!   [`Location`] expose the exception's components.
//! - [`NativeOutcome`] is the internal BIF dispatch protocol (return, raise,
//!   trap, yield, mailbox await, higher-order resume); application code does
//!   not match it directly.
//! - [`CatchFrame`] records the label and watermarks a `try`/`catch` needs.
//!
//! # Related crates
//!
//! Reason and stack-trace terms use `dreamvm_term::Term`; the identity types
//! they carry (`Atom`, `Pid`, `Ref`) come from `erly-symbols`. The interpreter
//! unwinds through `CatchFrame`s and materialises stack traces, and the
//! scheduler drives `NativeOutcome` traps and continuations. Those crates are
//! runtime-bound; this one is pure data.
//!
//! # Runtime stance
//!
//! This crate is synchronous and performs no I/O. It owns the data shapes and
//! constructors; unwinding, scheduling, and mailbox execution live in the
//! runtime crates. The `unsafe-arena` feature enables the helpers that detach
//! an escaping exception's terms from a process arena before that arena is
//! reclaimed.

mod app_env;
mod catch_frame;
mod class;
mod exception;
mod flags;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub mod resume;
mod stack_trace;

pub use app_env::AppEnvLookupError;
pub use catch_frame::CatchFrame;
pub use class::Class;
pub use exception::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use exception::OffHeapException;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use exception::{
    OwnedException, OwnedExceptionConstructionRejection, OwnedExceptionResidentInstallParts,
    OwnedExceptionTermLayout, OwnedExceptionTermLayoutRejection, OwnedExceptionTermRole,
    OwnedExceptionTermRoleIter, RESIDENT_EXCEPTION_TERM_CAPACITY, ResidentException,
    ResidentExceptionInstallMetadata,
};
pub use flags::ExceptionFlags;
pub use stack_trace::{Location, StackFrame, StackTrace};

/// Exact structured failures emitted by crypto's streaming-hash private NIFs.
///
/// This closed purpose type carries only pinned scalar metadata. The selected
/// scheduler joins it with the retained private-NIF identity and original
/// argument roots when it installs the reason and synthetic top frame.
#[doc(hidden)]
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CryptoHashNifErrorKind {
    /// `hash_init_nif/1` received an unknown digest type.
    InitBadDigestType,
    /// `hash_update_nif/2` received an invalid state.
    UpdateBadState,
    /// `hash_final_nif/1` received an invalid state.
    FinalBadState,
    /// `hash_final_xof_nif/2` received an invalid state.
    XofBadState,
    /// `hash_final_xof_nif/2` received an invalid bit length.
    XofBadLength,
    /// `hash_final_xof_nif/2` rejected a fixed digest output width.
    XofLowLevel,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl CryptoHashNifErrorKind {
    /// Private NIF function that owns this failure.
    #[must_use]
    pub const fn function(self) -> &'static str {
        match self {
            Self::InitBadDigestType => "hash_init_nif",
            Self::UpdateBadState => "hash_update_nif",
            Self::FinalBadState => "hash_final_nif",
            Self::XofBadState | Self::XofBadLength | Self::XofLowLevel => "hash_final_xof_nif",
        }
    }

    /// Arity of the private NIF that owns this failure.
    #[must_use]
    pub const fn arity(self) -> u32 {
        match self {
            Self::InitBadDigestType | Self::FinalBadState => 1,
            Self::UpdateBadState | Self::XofBadState | Self::XofBadLength | Self::XofLowLevel => 2,
        }
    }

    /// First element of the raw NIF reason tuple.
    #[must_use]
    pub const fn reason_id(self) -> &'static str {
        match self {
            Self::XofLowLevel => "error",
            Self::InitBadDigestType
            | Self::UpdateBadState
            | Self::FinalBadState
            | Self::XofBadState
            | Self::XofBadLength => "badarg",
        }
    }

    /// Zero-based C argument number carried in the raw reason map.
    #[must_use]
    pub const fn c_argument(self) -> i64 {
        match self {
            Self::InitBadDigestType
            | Self::UpdateBadState
            | Self::FinalBadState
            | Self::XofBadState => 0,
            Self::XofBadLength => 1,
            Self::XofLowLevel => -1,
        }
    }

    /// Pinned `hash.c` line carried in the raw reason map.
    #[must_use]
    pub const fn c_line(self) -> i64 {
        match self {
            Self::InitBadDigestType => 175,
            Self::UpdateBadState => 219,
            Self::FinalBadState => 253,
            Self::XofBadState => 571,
            Self::XofBadLength => 573,
            Self::XofLowLevel => 583,
        }
    }

    /// Pinned provider message carried in the raw reason tuple.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::InitBadDigestType => "Bad digest type",
            Self::UpdateBadState | Self::FinalBadState | Self::XofBadState => "Bad state",
            Self::XofBadLength => "Bad len",
            Self::XofLowLevel => "Low-level call EVP_DigestFinalXOF failed",
        }
    }
}

/// The sole async native-completion future under the selected term boundary.
///
/// The future owns no process-local term. It resolves to a consuming recipe
/// that runs only after the scheduler rejoins the exact destination process.
/// Owned return and exception values remain inside that recipe until the
/// scheduler installs them through the exact resident transaction.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub type TrapFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = TrapCompletion> + Send + 'static>>;

/// Process-independent completion of one parked native call.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a trap completion must be installed, resumed, or retired"]
pub enum TrapCompletion {
    /// Typed data or detached resources require destination-scoped building.
    Resume(Box<dyn ResumeRecipe + Send>),
}

/// Single-use destination-scoped continuation for one native completion.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub trait ResumeRecipe: Send + 'static {
    /// Consume the recipe under the scheduler's exact current-process context.
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure>;
}

/// One root-relative tuple path inside a selected mailbox reply.
///
/// The path is scalar, fixed-capacity metadata. It can cross a scheduler
/// boundary without carrying a resident word, term view, owner, or heap
/// capability. The empty path names the complete matched message root.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MailboxMessagePath {
    indices: [usize; 4],
    len: u8,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl MailboxMessagePath {
    /// Name the complete matched message.
    #[must_use]
    pub const fn root() -> Self {
        Self {
            indices: [0; 4],
            len: 0,
        }
    }

    /// Name one direct tuple field of the matched message.
    #[must_use]
    pub const fn tuple(index: usize) -> Self {
        Self {
            indices: [index, 0, 0, 0],
            len: 1,
        }
    }

    /// Name one tuple field nested below another tuple field.
    #[must_use]
    pub const fn tuple2(outer: usize, inner: usize) -> Self {
        Self {
            indices: [outer, inner, 0, 0],
            len: 2,
        }
    }

    /// Borrow the tuple ordinals without exposing a resident value.
    #[must_use]
    pub fn as_slice(&self) -> &[usize] {
        &self.indices[..usize::from(self.len)]
    }
}

/// One destination-independent mailbox return builder.
///
/// A function pointer, rather than a closure, keeps the retained terminal
/// rootless. The scheduler supplies either zero roots or the exact
/// root-relative message role named by [`MailboxResumeTerminal`].
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub type MailboxResumeBuild =
    for<'build> fn(
        &mut dreamvm_term::TermBuilder<'build>,
        dreamvm_term::TermBuildRootCohort<'build>,
    ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>;

/// Frozen return selected by one consumed mailbox recipe.
///
/// A destination retry retains this scalar recipe and repeats only the
/// destination transaction. It never re-enters the native recipe, rescans the
/// inbox, or reprojects the matched message.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum MailboxResumeTerminal {
    /// Return one exact role projected from the matched message.
    MessageRole(MailboxMessagePath),
    /// Build around one exact role projected from the matched message.
    MessageRoleBuild {
        /// Root-relative role supplied as build root zero.
        path: MailboxMessagePath,
        /// Destination-independent builder invoked afresh per attempt.
        build: MailboxResumeBuild,
    },
    /// Build one rootless return value.
    RootlessBuild {
        /// Destination-independent builder invoked afresh per attempt.
        build: MailboxResumeBuild,
    },
}

/// One consumed mailbox recipe plus its already selected terminal.
///
/// The recipe is retained only as an opaque retirement resource. No retry may
/// invoke it again. The request contains no `Term`, `ExecutionWord`, resident
/// root identifier, or VM capability.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a mailbox resume request must publish, retry, or retire"]
pub struct MailboxResumeRequest {
    retirement: Box<dyn MailboxResumeRecipe + Send>,
    terminal: MailboxResumeTerminal,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl MailboxResumeRequest {
    fn new(
        retirement: Box<dyn MailboxResumeRecipe + Send>,
        terminal: MailboxResumeTerminal,
    ) -> Self {
        Self {
            retirement,
            terminal,
        }
    }

    /// Borrow the frozen terminal for one destination attempt.
    #[must_use]
    pub const fn terminal(&self) -> &MailboxResumeTerminal {
        &self.terminal
    }

    /// Consume the request after its destination reaches a terminal.
    #[must_use]
    pub fn into_parts(self) -> (Box<dyn MailboxResumeRecipe + Send>, MailboxResumeTerminal) {
        (self.retirement, self.terminal)
    }
}

/// Prepublication rejection from one selected mailbox return attempt.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a mailbox return rejection must retry or settle"]
pub enum MailboxResumeRejection {
    /// A transient refusal retains the exact frozen terminal request.
    Retry(MailboxResumeRequest),
    /// The request reached a final typed failure and has retired.
    Failed(ResumeFailure),
}

/// Scheduler-owned operations for one selected mailbox resume.
///
/// Implementations bind these verbs to the sole resident matched-message root
/// and the exact parked call destination. Structural observations never lend
/// a term view outside the call.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub trait MailboxResumeDestination {
    /// Observe tuple arity at one root-relative path.
    fn tuple_arity(&mut self, path: MailboxMessagePath) -> Result<Option<usize>, ResumeFailure>;

    /// Observe canonical atom identity at one root-relative path.
    fn atom_identity(
        &mut self,
        path: MailboxMessagePath,
    ) -> Result<Option<erly_symbols::Atom>, ResumeFailure>;

    /// Attempt the already selected mailbox terminal atomically with cleanup.
    fn install_mailbox_return(
        &mut self,
        request: MailboxResumeRequest,
    ) -> Result<(), MailboxResumeRejection>;
}

/// Single-use outcome from one consumed selected mailbox recipe.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a mailbox resume disposition must be observed"]
pub struct MailboxResumeDisposition {
    retry: Option<MailboxResumeRequest>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl MailboxResumeDisposition {
    fn committed() -> Self {
        Self { retry: None }
    }

    fn retry(request: MailboxResumeRequest) -> Self {
        Self {
            retry: Some(request),
        }
    }

    /// Whether the destination committed the selected return.
    #[must_use]
    pub fn returned(&self) -> bool {
        self.retry.is_none()
    }

    /// Whether the exact frozen terminal must be retried.
    #[must_use]
    pub fn retrying(&self) -> bool {
        self.retry.is_some()
    }

    /// Consume the disposition into its optional retry request.
    #[must_use]
    pub fn into_retry(self) -> Option<MailboxResumeRequest> {
        self.retry
    }
}

/// Nonescaping structural view and terminal selector for one matched message.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct MailboxMessageResumeContext<'resume> {
    destination: &'resume mut dyn MailboxResumeDestination,
    terminal: ResumeContextTerminal,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'resume> MailboxMessageResumeContext<'resume> {
    /// Bind one exact matched-message destination.
    #[must_use]
    pub fn new(destination: &'resume mut dyn MailboxResumeDestination) -> Self {
        Self {
            destination,
            terminal: ResumeContextTerminal::Unattempted,
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Observe tuple arity without exposing the matched resident value.
    pub fn tuple_arity(
        &mut self,
        path: MailboxMessagePath,
    ) -> Result<Option<usize>, ResumeFailure> {
        self.destination.tuple_arity(path)
    }

    /// Observe atom identity without exposing the matched resident value.
    pub fn atom_identity(
        &mut self,
        path: MailboxMessagePath,
    ) -> Result<Option<erly_symbols::Atom>, ResumeFailure> {
        self.destination.atom_identity(path)
    }

    fn install(
        &mut self,
        retirement: Box<dyn MailboxResumeRecipe + Send>,
        terminal: MailboxResumeTerminal,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        if self.terminal != ResumeContextTerminal::Unattempted {
            return Err(ResumeFailure::new(ResumeFailureKind::Build, false));
        }
        self.terminal = ResumeContextTerminal::Failed;
        match self
            .destination
            .install_mailbox_return(MailboxResumeRequest::new(retirement, terminal))
        {
            Ok(()) => {
                self.terminal = ResumeContextTerminal::Returned;
                Ok(MailboxResumeDisposition::committed())
            }
            Err(MailboxResumeRejection::Retry(request)) => {
                self.terminal = ResumeContextTerminal::Unattempted;
                Ok(MailboxResumeDisposition::retry(request))
            }
            Err(MailboxResumeRejection::Failed(failure)) => Err(failure),
        }
    }

    /// Return one exact role of the matched message.
    pub fn return_message_role(
        &mut self,
        retirement: Box<dyn MailboxResumeRecipe + Send>,
        path: MailboxMessagePath,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        self.install(retirement, MailboxResumeTerminal::MessageRole(path))
    }

    /// Build one result around an exact role of the matched message.
    pub fn return_message_role_build(
        &mut self,
        retirement: Box<dyn MailboxResumeRecipe + Send>,
        path: MailboxMessagePath,
        build: MailboxResumeBuild,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        self.install(
            retirement,
            MailboxResumeTerminal::MessageRoleBuild { path, build },
        )
    }

    /// Return a rootless result after matching the current message.
    pub fn return_rootless(
        &mut self,
        retirement: Box<dyn MailboxResumeRecipe + Send>,
        build: MailboxResumeBuild,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        self.install(retirement, MailboxResumeTerminal::RootlessBuild { build })
    }

    /// Consume the context into its scheduler-observed terminal latch.
    #[must_use]
    pub fn into_terminal(self) -> ResumeContextTerminal {
        self.terminal
    }
}

/// Single-use terminal selector for timeout or interruption.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct MailboxResumeContext<'resume> {
    destination: &'resume mut dyn MailboxResumeDestination,
    terminal: ResumeContextTerminal,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'resume> MailboxResumeContext<'resume> {
    /// Bind one exact parked mailbox destination.
    #[must_use]
    pub fn new(destination: &'resume mut dyn MailboxResumeDestination) -> Self {
        Self {
            destination,
            terminal: ResumeContextTerminal::Unattempted,
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Return a rootless timeout or interruption result.
    pub fn return_rootless(
        &mut self,
        retirement: Box<dyn MailboxResumeRecipe + Send>,
        build: MailboxResumeBuild,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        self.resume_request(MailboxResumeRequest::new(
            retirement,
            MailboxResumeTerminal::RootlessBuild { build },
        ))
    }

    /// Retry one already selected terminal without invoking its recipe again.
    pub fn resume_request(
        &mut self,
        request: MailboxResumeRequest,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        if self.terminal != ResumeContextTerminal::Unattempted {
            return Err(ResumeFailure::new(ResumeFailureKind::Build, false));
        }
        self.terminal = ResumeContextTerminal::Failed;
        match self.destination.install_mailbox_return(request) {
            Ok(()) => {
                self.terminal = ResumeContextTerminal::Returned;
                Ok(MailboxResumeDisposition::committed())
            }
            Err(MailboxResumeRejection::Retry(request)) => {
                self.terminal = ResumeContextTerminal::Unattempted;
                Ok(MailboxResumeDisposition::retry(request))
            }
            Err(MailboxResumeRejection::Failed(failure)) => Err(failure),
        }
    }

    /// Consume the context into its scheduler-observed terminal latch.
    #[must_use]
    pub fn into_terminal(self) -> ResumeContextTerminal {
        self.terminal
    }
}

/// Move-only selected mailbox continuation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub trait MailboxResumeRecipe: Send + 'static {
    /// Consume one matched message through nonescaping structural verbs.
    fn resume_message(
        self: Box<Self>,
        context: &mut MailboxMessageResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, ResumeFailure>;

    /// Consume one exact timeout terminal.
    fn resume_timed_out(
        self: Box<Self>,
        context: &mut MailboxResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, ResumeFailure>;

    /// Consume one explicit nonfatal interruption terminal.
    fn resume_interrupted(
        self: Box<Self>,
        context: &mut MailboxResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, ResumeFailure>;
}

/// Rootless start of one selected native mailbox await.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a mailbox await start must install or retire"]
pub struct MailboxAwaitStart {
    target: dreamvm_term::Pid,
    timeout_ms: Option<u64>,
    recipe: Box<dyn MailboxResumeRecipe + Send>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl MailboxAwaitStart {
    /// Form one rootless mailbox await before any alias or monitor is minted.
    #[must_use]
    pub fn new(
        target: dreamvm_term::Pid,
        timeout_ms: Option<u64>,
        recipe: Box<dyn MailboxResumeRecipe + Send>,
    ) -> Self {
        Self {
            target,
            timeout_ms,
            recipe,
        }
    }

    /// Consume the start into scheduler-owned scalar admission fields.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        dreamvm_term::Pid,
        Option<u64>,
        Box<dyn MailboxResumeRecipe + Send>,
    ) {
        (self.target, self.timeout_ms, self.recipe)
    }
}

/// Host-only data for one `prim_file:list_dir/1` filename warning.
///
/// The detached trap retains the stable caller identity and raw filename
/// bytes only. The scheduler samples the caller's current group leader and
/// system time while preparing the post-completion logger transaction; no
/// process term or heap authority crosses the trap boundary.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a filename warning must settle with its list_dir return"]
pub struct FilenameWarning {
    caller: dreamvm_term::Pid,
    raw_name: Box<[u8]>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl FilenameWarning {
    /// Form one process-independent warning description.
    #[must_use]
    pub fn new(caller: dreamvm_term::Pid, raw_name: Box<[u8]>) -> Self {
        Self { caller, raw_name }
    }

    /// Consume the warning into its host-only fields.
    #[must_use]
    pub fn into_parts(self) -> (dreamvm_term::Pid, Box<[u8]>) {
        (self.caller, self.raw_name)
    }

    /// Borrow the host-only fields while a destination prepares one attempt.
    #[must_use]
    pub fn parts(&self) -> (&dreamvm_term::Pid, &[u8]) {
        (&self.caller, &self.raw_name)
    }
}

/// Process-independent source for one selected `prim_file:list_dir/1` return.
///
/// A prepared term plan is scheduler-thread-bound and cannot be retained by a
/// `Send` trap recipe. This host-only source seals a fresh one for each
/// destination attempt without repeating the filesystem operation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub trait PrimFileListDirReturnPlan: Send + 'static {
    /// Seal one rootless return plan from immutable host data.
    fn prepare_plan(
        &self,
    ) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection>;
}

/// Exact rootless request for the selected `prim_file:list_dir/1` terminal.
///
/// This request is the retry owner. It contains no `Term`, `ExecutionWord`,
/// resident route, ingress token, or VM capability.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a list_dir resume request must publish, retry, or retire"]
pub struct PrimFileListDirResumeRequest {
    warnings: Vec<FilenameWarning>,
    return_source: Box<dyn PrimFileListDirReturnPlan + Send>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrimFileListDirResumeRequest {
    #[must_use]
    fn new(
        warnings: Vec<FilenameWarning>,
        return_source: Box<dyn PrimFileListDirReturnPlan + Send>,
    ) -> Self {
        Self {
            warnings,
            return_source,
        }
    }

    /// Borrow the immutable warning descriptions for one preparation attempt.
    #[must_use]
    pub fn warnings(&self) -> &[FilenameWarning] {
        &self.warnings
    }

    /// Seal one thread-bound return plan for the current attempt.
    pub fn prepare_return_plan(
        &self,
    ) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection>
    {
        self.return_source.prepare_plan()
    }

    /// Consume the exact request into its retry-owned sources.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        Vec<FilenameWarning>,
        Box<dyn PrimFileListDirReturnPlan + Send>,
    ) {
        (self.warnings, self.return_source)
    }
}

/// Prepublication outcome from the purpose-specific list-directory terminal.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a list_dir destination rejection must retry or settle"]
pub enum PrimFileListDirResumeRejection {
    /// A transient preparation refusal retains the exact rootless request.
    Retry(PrimFileListDirResumeRequest),
    /// The request reached a final typed failure and has already retired.
    Failed(ResumeFailure),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PrimFileListDirResumeRejection {
    /// Retain the exact request for another scheduler-owned attempt.
    #[must_use]
    pub fn retry(request: PrimFileListDirResumeRequest) -> Self {
        Self::Retry(request)
    }

    /// Record one final failure after the request has retired.
    #[must_use]
    pub fn failed(failure: ResumeFailure) -> Self {
        Self::Failed(failure)
    }
}

/// Scheduler-owned destination operations for one native resume.
///
/// Implementations join the exact current resident, its complete root
/// inventory, atom authority, and unpublished output slot. Generic native and
/// fiber traps publish X0; a direct ProcessBIF first validates its saved X0
/// continuation through the same destination implementation. Rejection leaves
/// every resident root and heap-policy word unchanged.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub trait ResumeDestination {
    /// Atomically install one move-only same-VM detached result.
    fn install_return_detached_term(
        &mut self,
        _value: dreamvm_term::DetachedTerm,
    ) -> Result<(), ResumeFailure> {
        Err(ResumeFailure::new(ResumeFailureKind::Install, false))
    }

    /// Atomically import and install one same-VM owned result.
    fn install_return_owned_term(
        &mut self,
        _value: dreamvm_term::OwnedTerm,
    ) -> Result<(), ResumeFailure> {
        Err(ResumeFailure::new(ResumeFailureKind::Install, false))
    }

    /// Atomically import one owned role and build its enclosing result.
    fn install_return_owned_term_build(
        &mut self,
        _value: dreamvm_term::OwnedTerm,
        _plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        Err(ResumeFailure::new(ResumeFailureKind::Install, false))
    }

    /// Atomically install one sealed destination-independent result plan.
    fn install_return_term(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure>;

    /// Prepare and settle `prim_file:list_dir/1` warnings with its return.
    ///
    /// A retry returns the intact rootless request. Success means the return
    /// is resident and every best-effort warning has reached its sole
    /// publication terminal before the caller can become runnable.
    fn install_prim_file_list_dir_return(
        &mut self,
        _request: PrimFileListDirResumeRequest,
    ) -> Result<(), PrimFileListDirResumeRejection> {
        Err(PrimFileListDirResumeRejection::Failed(ResumeFailure::new(
            ResumeFailureKind::Install,
            false,
        )))
    }

    /// Atomically install `pg:demonitor/2`'s `ok` and flush queued events for
    /// the exact subscription reference before the caller becomes runnable.
    fn install_pg_demonitor_return(
        &mut self,
        _reference: dreamvm_term::Ref,
        _plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        Err(ResumeFailure::new(ResumeFailureKind::Install, false))
    }

    /// Atomically build and install one fresh generic exception reason.
    fn install_raise_term(
        &mut self,
        class: Class,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure>;

    /// Atomically import ordered owned roles and build one fresh exception.
    fn install_raise_owned_terms_build(
        &mut self,
        _class: Class,
        _values: Vec<dreamvm_term::OwnedTerm>,
        _plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), ResumeFailure> {
        Err(ResumeFailure::new(ResumeFailureKind::Install, false))
    }

    /// Atomically install one owned exception into the current resident.
    fn install_raise_owned_exception(
        &mut self,
        exception: OwnedException,
    ) -> Result<(), ResumeFailure>;
}

/// Nonescaping scheduler authority for one native-completion transaction.
///
/// The scheduler constructs this capability only after it has joined the exact
/// current heap, complete root inventory, destination atom authority, and one
/// unpublished output slot selected by the parked trap holder. The context is
/// single-use and thread-bound. It exposes no process, heap, root, atom-table,
/// or execution-word handle.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ResumeContext<'resume> {
    destination: &'resume mut dyn ResumeDestination,
    terminal: ResumeContextTerminal,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Scheduler-observed terminal state of one destination-scoped resume.
///
/// The context owns this latch independently of the disposition returned to
/// recipe code. Once a destination reports a committed return, dropping that
/// disposition or subsequently returning an error cannot hide publication
/// from the scheduler.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeContextTerminal {
    /// The recipe never attempted a destination publication.
    Unattempted,
    /// A destination operation began but did not report a commit.
    Failed,
    /// The destination atomically published a normal return in X0.
    Returned,
    /// The destination atomically published a resident exception.
    Raised,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'resume> ResumeContext<'resume> {
    /// Bind one exact scheduler destination for a single resume attempt.
    #[must_use]
    pub fn new(destination: &'resume mut dyn ResumeDestination) -> Self {
        Self {
            destination,
            terminal: ResumeContextTerminal::Unattempted,
            _thread_bound: core::marker::PhantomData,
        }
    }

    fn begin_attempt(&mut self) -> Result<(), ResumeFailure> {
        if self.terminal != ResumeContextTerminal::Unattempted {
            return Err(ResumeFailure::new(ResumeFailureKind::Build, false));
        }
        self.terminal = ResumeContextTerminal::Failed;
        Ok(())
    }

    /// Consume the context and expose its scheduler terminal latch.
    ///
    /// The scheduler reads this value after the recipe returns or unwinds. It
    /// is the publication authority; a recipe's returned disposition is only
    /// a consistency check and cannot override a committed terminal.
    #[must_use]
    pub fn into_terminal(self) -> ResumeContextTerminal {
        self.terminal
    }

    /// Build and install one destination-scoped result graph.
    ///
    /// # Errors
    ///
    /// Returns a typed build or destination rejection. The callback receives
    /// no resident root handles because a detached trap recipe retains no
    /// process-owned values. Calling a second terminal operation rejects.
    pub fn return_term(
        &mut self,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, build)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::Build, false))?;
        self.destination.install_return_term(plan)?;
        self.terminal = ResumeContextTerminal::Returned;
        Ok(ResumeDisposition::committed_return())
    }

    /// Install one already sealed destination-independent result plan.
    ///
    /// Semantic providers use this after compiling a process-independent wire
    /// value. The plan still joins the exact destination inventory only inside
    /// [`ResumeDestination::install_return_term`].
    ///
    /// # Errors
    ///
    /// Returns the destination's typed prepublication rejection. Calling a
    /// second terminal operation rejects without consuming another plan.
    #[doc(hidden)]
    pub fn return_prepared_term(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination.install_return_term(plan)?;
        self.terminal = ResumeContextTerminal::Returned;
        Ok(ResumeDisposition::committed_return())
    }

    /// Settle one selected `prim_file:list_dir/1` return and its ordered
    /// best-effort logger warnings as one destination transaction.
    ///
    /// A transient destination refusal produces a retry disposition that owns
    /// the same rootless request. The trap body and filesystem operation are
    /// never replayed.
    pub fn return_prim_file_list_dir(
        &mut self,
        warnings: Vec<FilenameWarning>,
        return_source: Box<dyn PrimFileListDirReturnPlan + Send>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.return_prim_file_list_dir_request(PrimFileListDirResumeRequest::new(
            warnings,
            return_source,
        ))
    }

    fn return_prim_file_list_dir_request(
        &mut self,
        request: PrimFileListDirResumeRequest,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        match self.destination.install_prim_file_list_dir_return(request) {
            Ok(()) => {
                self.terminal = ResumeContextTerminal::Returned;
                Ok(ResumeDisposition::committed_return())
            }
            Err(PrimFileListDirResumeRejection::Retry(request)) => {
                self.terminal = ResumeContextTerminal::Unattempted;
                Ok(ResumeDisposition::retry(Box::new(
                    PrimFileListDirRetryRecipe { request },
                )))
            }
            Err(PrimFileListDirResumeRejection::Failed(failure)) => Err(failure),
        }
    }

    /// Install `pg:demonitor/2`'s prepared `ok` result only after the
    /// destination has removed every already-queued notification for `reference`.
    ///
    /// # Errors
    ///
    /// Returns a typed prepublication rejection. Calling a second terminal
    /// operation rejects without consuming another plan.
    #[doc(hidden)]
    pub fn return_pg_demonitor(
        &mut self,
        reference: dreamvm_term::Ref,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination
            .install_pg_demonitor_return(reference, plan)?;
        self.terminal = ResumeContextTerminal::Returned;
        Ok(ResumeDisposition::committed_return())
    }

    /// Import and install one exact process-independent owned result.
    ///
    /// # Errors
    ///
    /// Returns the destination's typed prepublication rejection. Calling a
    /// second terminal operation rejects without consuming another owner.
    pub fn return_owned_term(
        &mut self,
        value: dreamvm_term::OwnedTerm,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination.install_return_owned_term(value)?;
        self.terminal = ResumeContextTerminal::Returned;
        Ok(ResumeDisposition::committed_return())
    }

    /// Install one same-VM detached result without publishing it through the
    /// cloneable owned-term boundary.
    ///
    /// # Errors
    ///
    /// Returns the destination's typed prepublication rejection. Calling a
    /// second terminal operation rejects without consuming another owner.
    pub fn return_detached_term(
        &mut self,
        value: dreamvm_term::DetachedTerm,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination.install_return_detached_term(value)?;
        self.terminal = ResumeContextTerminal::Returned;
        Ok(ResumeDisposition::committed_return())
    }

    /// Import one owned role while building its destination-scoped envelope.
    ///
    /// The callback receives exactly one retained root. Plan construction
    /// finishes before the single-use destination terminal begins.
    ///
    /// # Errors
    ///
    /// Returns a typed build or destination rejection. Calling a second
    /// terminal operation rejects without consuming another owner.
    pub fn return_owned_term_build(
        &mut self,
        value: dreamvm_term::OwnedTerm,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let plan = dreamvm_term::PreparedTermBuildPlan::build(1, build)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::Build, false))?;
        self.begin_attempt()?;
        self.destination
            .install_return_owned_term_build(value, plan)?;
        self.terminal = ResumeContextTerminal::Returned;
        Ok(ResumeDisposition::committed_return())
    }

    /// Build and install one fresh destination-scoped exception reason.
    ///
    /// The callback selects exactly one reason graph and receives no resident
    /// root handles because a detached trap recipe retains no process-owned
    /// values. The destination derives the generic OTP flags and empty trace
    /// from `class`, commits the complete old root inventory together with the
    /// new graph, and publishes one opaque resident exception holder.
    ///
    /// # Errors
    ///
    /// Returns a typed build or destination rejection. Calling a second
    /// terminal operation rejects.
    pub fn raise_term(
        &mut self,
        class: Class,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, build)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::Build, false))?;
        self.destination.install_raise_term(class, plan)?;
        self.terminal = ResumeContextTerminal::Raised;
        Ok(ResumeDisposition::committed_raise())
    }

    /// Import ordered owned roles while building one fresh exception reason.
    ///
    /// The roles and prepared plan remain process-independent until the exact
    /// scheduler destination joins them to its complete resident inventory.
    /// The destination derives the generic OTP flags and empty trace from
    /// `class` and publishes the complete exception atomically.
    ///
    /// # Errors
    ///
    /// Returns the destination's typed prepublication rejection. Calling a
    /// second terminal operation rejects without consuming another cohort.
    pub fn raise_owned_terms_build(
        &mut self,
        class: Class,
        values: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination
            .install_raise_owned_terms_build(class, values, plan)?;
        self.terminal = ResumeContextTerminal::Raised;
        Ok(ResumeDisposition::committed_raise())
    }

    /// Install one owned exception and finish this resume transaction.
    ///
    /// # Errors
    ///
    /// Returns the destination's typed prepublication rejection. The intact
    /// exception cohort is consumed into exactly one destination terminal.
    pub fn raise_owned_exception(
        &mut self,
        exception: OwnedException,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination.install_raise_owned_exception(exception)?;
        self.terminal = ResumeContextTerminal::Raised;
        Ok(ResumeDisposition::committed_raise())
    }
}

/// Opaque successful terminal from one consumed resume recipe.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "the scheduler must settle the resumed resident terminal"]
pub struct ResumeDisposition {
    kind: ResumeDispositionKind,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum ResumeDispositionKind {
    Returned,
    Raised,
    Retry(Box<dyn ResumeRecipe + Send>),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeDisposition {
    const fn committed_return() -> Self {
        Self {
            kind: ResumeDispositionKind::Returned,
        }
    }

    const fn committed_raise() -> Self {
        Self {
            kind: ResumeDispositionKind::Raised,
        }
    }

    fn retry(recipe: Box<dyn ResumeRecipe + Send>) -> Self {
        Self {
            kind: ResumeDispositionKind::Retry(recipe),
        }
    }

    /// Whether the recipe atomically installed a normal result in X0.
    #[must_use]
    pub fn returned(&self) -> bool {
        matches!(self.kind, ResumeDispositionKind::Returned)
    }

    /// Whether the recipe atomically installed an exception in the resident.
    #[must_use]
    pub fn raised(&self) -> bool {
        matches!(self.kind, ResumeDispositionKind::Raised)
    }

    /// Whether this attempt retained its exact recipe for another turn.
    #[must_use]
    pub fn retrying(&self) -> bool {
        matches!(self.kind, ResumeDispositionKind::Retry(_))
    }

    /// Consume a retry disposition into its exact rootless recipe.
    #[must_use]
    pub fn into_retry(self) -> Option<Box<dyn ResumeRecipe + Send>> {
        match self.kind {
            ResumeDispositionKind::Retry(recipe) => Some(recipe),
            ResumeDispositionKind::Returned | ResumeDispositionKind::Raised => None,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PrimFileListDirRetryRecipe {
    request: PrimFileListDirResumeRequest,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for PrimFileListDirRetryRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_prim_file_list_dir_request(self.request)
    }
}

/// Scalar failure category from one consumed resume transaction.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeFailureKind {
    /// The target process or exact resident lease no longer exists.
    DestinationUnavailable,
    /// Destination atom resolution or admission failed.
    AtomResolution,
    /// The complete mutable resident root inventory was rejected.
    RootInventory,
    /// Typed result or exception construction failed before publication.
    Build,
    /// The prepared destination transaction rejected before publication.
    Install,
    /// A recipe or contained owner panicked during a guarded terminal.
    Panicked,
}

/// Consumed failure from one destination-scoped resume attempt.
///
/// The value owns no recipe, term, root, or rollback state. All unpublished
/// owners have already reached their one terminal before it is returned.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResumeFailure {
    kind: ResumeFailureKind,
    retirement_incident: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeFailure {
    /// Construct one settled scalar failure after unpublished owners retire.
    #[must_use]
    pub const fn new(kind: ResumeFailureKind, retirement_incident: bool) -> Self {
        Self {
            kind,
            retirement_incident,
        }
    }

    /// Typed scalar failure category.
    #[must_use]
    pub fn kind(&self) -> ResumeFailureKind {
        self.kind
    }

    /// Whether a contained owner panicked while reaching its terminal.
    #[must_use]
    pub fn retirement_incident(&self) -> bool {
        self.retirement_incident
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod resume_context_tests {
    use super::*;
    use erly_symbols::Atom;

    macro_rules! require_not_impl {
        ($type:ty, $bound:path) => {{
            struct Check<T: ?Sized>(core::marker::PhantomData<T>);
            trait AmbiguousIfImpl<A> {
                fn check() {}
            }
            impl<T: ?Sized> AmbiguousIfImpl<()> for Check<T> {}
            impl<T: ?Sized + $bound> AmbiguousIfImpl<u8> for Check<T> {}
            let _ = <Check<$type> as AmbiguousIfImpl<_>>::check;
        }};
    }

    #[derive(Default)]
    struct Destination {
        terms: usize,
        list_dir_attempts: usize,
        owned_terms: usize,
        owned_builds: usize,
        owned_raises: usize,
        exceptions: usize,
        reject: bool,
        retry_list_dir_once: bool,
    }

    impl ResumeDestination for Destination {
        fn install_return_owned_term(
            &mut self,
            _value: dreamvm_term::OwnedTerm,
        ) -> Result<(), ResumeFailure> {
            self.owned_terms += 1;
            if self.reject {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            Ok(())
        }

        fn install_return_owned_term_build(
            &mut self,
            _value: dreamvm_term::OwnedTerm,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.owned_builds += 1;
            if self.reject {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            Ok(())
        }

        fn install_return_term(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.terms += 1;
            if self.reject {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            Ok(())
        }

        fn install_prim_file_list_dir_return(
            &mut self,
            request: PrimFileListDirResumeRequest,
        ) -> Result<(), PrimFileListDirResumeRejection> {
            self.list_dir_attempts += 1;
            if core::mem::take(&mut self.retry_list_dir_once) {
                return Err(PrimFileListDirResumeRejection::retry(request));
            }
            let _plan = request.prepare_return_plan().map_err(|_| {
                PrimFileListDirResumeRejection::failed(ResumeFailure::new(
                    ResumeFailureKind::Build,
                    false,
                ))
            })?;
            Ok(())
        }

        fn install_raise_term(
            &mut self,
            _class: Class,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.exceptions += 1;
            if self.reject {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            Ok(())
        }

        fn install_raise_owned_terms_build(
            &mut self,
            _class: Class,
            values: Vec<dreamvm_term::OwnedTerm>,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            assert_eq!(values.len(), 2);
            self.owned_raises += 1;
            if self.reject {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            Ok(())
        }

        fn install_raise_owned_exception(
            &mut self,
            _exception: OwnedException,
        ) -> Result<(), ResumeFailure> {
            self.exceptions += 1;
            if self.reject {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            Ok(())
        }
    }

    #[test]
    fn resume_context_is_one_shot_and_exposes_only_named_result_builders() {
        let mut destination = Destination::default();
        let mut context = ResumeContext::new(&mut destination);
        assert!(
            context
                .return_term(|builder, roots| {
                    assert!(roots.is_empty());
                    let ok = builder.atom(Atom::known("ok"))?;
                    builder.select_result(ok)
                })
                .unwrap()
                .returned()
        );
        let repeated = context.return_term(|builder, _roots| {
            let ok = builder.atom(Atom::known("ok"))?;
            builder.select_result(ok)
        });
        assert!(matches!(
            repeated,
            Err(failure) if failure.kind() == ResumeFailureKind::Build
        ));
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(destination.terms, 1);

        let mut context = ResumeContext::new(&mut destination);
        assert!(
            context
                .return_term(|builder, _roots| {
                    let error = builder.atom(Atom::known("error"))?;
                    let closed = builder.atom(Atom::known("closed"))?;
                    let tuple = builder.tuple(&[error, closed])?;
                    builder.select_result(tuple)
                })
                .unwrap()
                .returned()
        );
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(destination.terms, 2);

        let mut context = ResumeContext::new(&mut destination);
        assert!(
            context
                .return_owned_term(dreamvm_term::OwnedTerm::portable_atom(Atom::known("ready")))
                .unwrap()
                .returned()
        );
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(destination.owned_terms, 1);

        let mut context = ResumeContext::new(&mut destination);
        assert!(
            context
                .return_owned_term_build(
                    dreamvm_term::OwnedTerm::portable_small(17).unwrap(),
                    |builder, roots| {
                        let value = builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        let ok = builder.atom(Atom::known("ok"))?;
                        let tuple = builder.tuple(&[ok, value])?;
                        builder.select_result(tuple)
                    },
                )
                .unwrap()
                .returned()
        );
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(destination.owned_builds, 1);

        let exception = OwnedException::from_term_cohort(
            Class::Error,
            ExceptionFlags::new(),
            StackTrace::empty(),
            false,
            OwnedExceptionTermLayout::new(false, false, false, false, false, false).unwrap(),
            dreamvm_term::OwnedTermCohort::new(vec![dreamvm_term::OwnedTerm::portable_nil()])
                .unwrap(),
        )
        .unwrap();
        let mut context = ResumeContext::new(&mut destination);
        assert!(context.raise_owned_exception(exception).unwrap().raised());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Raised);
        assert_eq!(destination.exceptions, 1);

        let mut context = ResumeContext::new(&mut destination);
        assert!(
            context
                .raise_term(Class::Error, |builder, roots| {
                    assert!(roots.is_empty());
                    let tag = builder.atom(Atom::known("failed_load_cacerts"))?;
                    let reason = builder.tuple(&[tag])?;
                    builder.select_result(reason)
                })
                .unwrap()
                .raised()
        );
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Raised);
        assert_eq!(destination.exceptions, 2);

        let plan = dreamvm_term::PreparedTermBuildPlan::build(2, |builder, roots| {
            let tag = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let detail = builder.existing(
                roots
                    .get(1)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let reason = builder.tuple(&[tag, detail])?;
            builder.select_result(reason)
        })
        .unwrap();
        let mut context = ResumeContext::new(&mut destination);
        assert!(
            context
                .raise_owned_terms_build(
                    Class::Exit,
                    vec![
                        dreamvm_term::OwnedTerm::portable_atom(Atom::known("shutdown")),
                        dreamvm_term::OwnedTerm::portable_small(73).unwrap(),
                    ],
                    plan,
                )
                .unwrap()
                .raised()
        );
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Raised);
        assert_eq!(destination.owned_raises, 1);

        destination.reject = true;
        let mut context = ResumeContext::new(&mut destination);
        assert!(matches!(
            context.return_term(|builder, _roots| {
                let ok = builder.atom(Atom::known("ok"))?;
                builder.select_result(ok)
            }),
            Err(failure) if failure.kind() == ResumeFailureKind::Install
        ));
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Failed);
    }

    #[test]
    fn resume_context_latch_outlives_recipe_disposition_and_error_reporting() {
        let mut destination = Destination::default();
        let mut context = ResumeContext::new(&mut destination);

        let disposition = context
            .return_term(|builder, _roots| {
                let ok = builder.atom(Atom::known("ok"))?;
                builder.select_result(ok)
            })
            .unwrap();
        drop(disposition);
        let reported = Err::<(), _>(ResumeFailure::new(ResumeFailureKind::Panicked, false));
        assert!(reported.is_err());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
    }

    struct TestListDirReturnSource(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl PrimFileListDirReturnPlan for TestListDirReturnSource {
        fn prepare_plan(
            &self,
        ) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection>
        {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
                assert!(roots.is_empty());
                let ok = builder.atom(Atom::known("ok"))?;
                builder.select_result(ok)
            })
        }
    }

    #[test]
    fn list_dir_retry_retains_one_host_source_and_reenters_unattempted() {
        let preparations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut destination = Destination {
            retry_list_dir_once: true,
            ..Destination::default()
        };
        let mut context = ResumeContext::new(&mut destination);
        let disposition = context
            .return_prim_file_list_dir(
                Vec::new(),
                Box::new(TestListDirReturnSource(std::sync::Arc::clone(
                    &preparations,
                ))),
            )
            .expect("the first attempt retains an exact retry");
        assert!(disposition.retrying());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Unattempted);
        let recipe = disposition.into_retry().expect("retry owns one recipe");

        let mut context = ResumeContext::new(&mut destination);
        let disposition = recipe
            .resume(&mut context)
            .expect("the retained recipe reaches one destination commit");
        assert!(disposition.returned());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(destination.list_dir_attempts, 2);
        assert_eq!(preparations.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    struct TestMailboxRecipe(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl MailboxResumeRecipe for TestMailboxRecipe {
        fn resume_message(
            self: Box<Self>,
            context: &mut MailboxMessageResumeContext<'_>,
        ) -> Result<MailboxResumeDisposition, ResumeFailure> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(context.tuple_arity(MailboxMessagePath::root())?, Some(2));
            context.return_message_role(self, MailboxMessagePath::tuple(1))
        }

        fn resume_timed_out(
            self: Box<Self>,
            context: &mut MailboxResumeContext<'_>,
        ) -> Result<MailboxResumeDisposition, ResumeFailure> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            context.return_rootless(self, test_mailbox_atom)
        }

        fn resume_interrupted(
            self: Box<Self>,
            context: &mut MailboxResumeContext<'_>,
        ) -> Result<MailboxResumeDisposition, ResumeFailure> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            context.return_rootless(self, test_mailbox_atom)
        }
    }

    fn test_mailbox_atom<'build>(
        builder: &mut dreamvm_term::TermBuilder<'build>,
        roots: dreamvm_term::TermBuildRootCohort<'build>,
    ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
        assert!(roots.is_empty());
        let ready = builder.atom(Atom::known("ready"))?;
        builder.select_result(ready)
    }

    #[derive(Default)]
    struct TestMailboxDestination {
        attempts: usize,
        retry_once: bool,
    }

    impl MailboxResumeDestination for TestMailboxDestination {
        fn tuple_arity(
            &mut self,
            path: MailboxMessagePath,
        ) -> Result<Option<usize>, ResumeFailure> {
            assert_eq!(path, MailboxMessagePath::root());
            Ok(Some(2))
        }

        fn atom_identity(
            &mut self,
            _path: MailboxMessagePath,
        ) -> Result<Option<Atom>, ResumeFailure> {
            Ok(None)
        }

        fn install_mailbox_return(
            &mut self,
            request: MailboxResumeRequest,
        ) -> Result<(), MailboxResumeRejection> {
            self.attempts += 1;
            assert!(matches!(
                request.terminal(),
                MailboxResumeTerminal::MessageRole(path)
                    if *path == MailboxMessagePath::tuple(1)
            ));
            if core::mem::take(&mut self.retry_once) {
                return Err(MailboxResumeRejection::Retry(request));
            }
            Ok(())
        }
    }

    #[test]
    fn mailbox_retry_reuses_the_frozen_terminal_without_reinvoking_recipe() {
        let invocations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut destination = TestMailboxDestination {
            retry_once: true,
            ..TestMailboxDestination::default()
        };
        let recipe: Box<dyn MailboxResumeRecipe + Send> =
            Box::new(TestMailboxRecipe(std::sync::Arc::clone(&invocations)));
        let mut context = MailboxMessageResumeContext::new(&mut destination);
        let disposition = recipe
            .resume_message(&mut context)
            .expect("the first destination attempt retains its exact request");
        assert!(disposition.retrying());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Unattempted);
        assert_eq!(invocations.load(std::sync::atomic::Ordering::Relaxed), 1);

        let request = disposition.into_retry().expect("retry owns one request");
        let mut context = MailboxResumeContext::new(&mut destination);
        let disposition = context
            .resume_request(request)
            .expect("the frozen terminal reaches one commit");
        assert!(disposition.returned());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(invocations.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(destination.attempts, 2);
    }

    #[test]
    fn resume_context_is_thread_bound() {
        require_not_impl!(ResumeContext<'static>, Send);
        require_not_impl!(ResumeContext<'static>, Sync);
        require_not_impl!(MailboxResumeContext<'static>, Send);
        require_not_impl!(MailboxMessageResumeContext<'static>, Send);
    }
}

/// Traversal order for an ETS fold continuation.
///
/// Pre-snapshot is taken before the fold begins, so `Left` means indices
/// advance 0..n and `Right` means they advance n..0. The kind is kept in
/// the continuation primarily for diagnostic trace; the objects Vec is
/// already ordered correctly before the continuation is constructed.
///
/// Defined here (alongside `NativeOutcome` and `ApplyFunContinuation`) so that
/// `dreamvm-process` can carry a `PendingApplyFun` without depending on the
/// ETS crate.
#[derive(Debug, Clone, PartialEq)]
pub enum EtsFoldKind {
    /// Fold left: iterate objects in ascending index order.
    Left,
    /// Fold right: iterate objects in descending index order.
    Right,
}

/// The two-call dedup state for `lists:umerge/3` and `lists:usort/2`.
///
/// OTP defines two elements as equal under an ordering fun iff
/// `Fun(Last, Elem)` AND `Fun(Elem, Last)` are both `true`. Each call is a
/// distinct dispatch step that may yield *between* the two, so the first
/// result (`le`) is carried across the yield in `sub`. Plain data; the driver
/// lives in `dreamvm-bif-lists`.
#[derive(Debug, Clone, PartialEq)]
pub struct DedupState {
    /// Index into the merged/sorted source Vec being scanned for duplicates.
    pub dedup_idx: usize,
    /// Survivors accumulated so far (first of each equivalence class).
    pub result: Vec<dreamvm_term::Term>,
    /// Which of the two equivalence comparator calls is in flight.
    pub sub: DedupSub,
}

/// Which comparator call of the two-call equivalence check is outstanding.
#[derive(Debug, Clone, PartialEq)]
pub enum DedupSub {
    /// Awaiting `Fun(last, elem)` -- the first of the equivalence pair.
    AwaitLe,
    /// Awaiting `Fun(elem, last)` -- carries the result of `Fun(last, elem)`.
    AwaitGe {
        /// Result of the first comparator call (`Fun(last, elem)`).
        le: bool,
    },
}

/// Phase of a `lists:merge/3` / `lists:umerge/3` two-pointer merge.
#[derive(Debug, Clone, PartialEq)]
pub enum MergePhase {
    /// Plain merge: when both cursors are consumed, emit `out` and finish.
    Merge,
    /// `umerge/3` dedup pass over the merged Vec (`out`).
    Dedup(DedupState),
}

/// Bottom-up merge-sort control state for `lists:sort/2`, `lists:usort/2`,
/// and `maps:iterator/2` (fun-order).
///
/// Plain data so it can live in `dreamvm-error` alongside the continuation
/// enum; the `start`/`step` driver methods are inherent impls in
/// `dreamvm-bif-lists` (which already depends on `dreamvm-error`). The driver
/// mirrors the synchronous `merge_sort_by_fun` bottom-up sort exactly, so the
/// resumable path produces a byte-identical ordering.
#[derive(Debug, Clone, PartialEq)]
pub struct MergeSortState {
    /// Source Vec for the current pass.
    pub src: Vec<dreamvm_term::Term>,
    /// Scratch buffer the current pass merges into.
    pub buf: Vec<dreamvm_term::Term>,
    /// Total element count (constant across passes).
    pub n: usize,
    /// Current run width (1, 2, 4, ...); the sort is done when `width >= n`.
    pub width: usize,
    /// Current run-pair offset within this pass.
    pub i: usize,
    /// Inner `merge_slices` left-run start (absolute index into `src`).
    pub left: usize,
    /// Inner `merge_slices` boundary between the two runs.
    pub mid: usize,
    /// Inner `merge_slices` right-run end (exclusive).
    pub right: usize,
    /// Inner cursor into the left run.
    pub ai: usize,
    /// Inner cursor into the right run.
    pub bi: usize,
    /// Inner write cursor into `buf`.
    pub di: usize,
}

/// Post-sort handling for `ListsSort`.
#[derive(Debug, Clone, PartialEq)]
pub enum SortPost {
    /// `lists:sort/2`: return the sorted list.
    Plain,
    /// `lists:usort/2`: dedup pass after the sort (reuses `DedupState`).
    /// `None` until the sort completes and the dedup pass is initialised.
    Usort(Option<DedupState>),
    /// `maps:iterator/2` fun-order: wrap as `[SortedKeys | Map]`.
    MapsIterator {
        /// The original map, threaded so the resume hook can build the
        /// `[SortedKeys | Map]` improper list.
        map: dreamvm_term::Term,
    },
}

/// Cipher-suite field selected by one SSL user-filter callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum SslFilterComponent {
    /// `key_exchange` suite field.
    KeyExchange,
    /// `cipher` suite field.
    Cipher,
    /// `mac` suite field.
    Mac,
    /// `prf` suite field.
    Prf,
}

/// Typed continuation for a higher-order BIF that has called `apply_fun` and
/// needs to resume after the closure parks (receive / yield / async trap).
///
/// Lives in `dreamvm-error` (alongside `NativeOutcome`) so both
/// `dreamvm-process` (which carries the continuation on `PendingApplyFun`) and
/// `dreamvm-interp` (which installs and consumes it at the dispatch sites) can
/// name the type without a same-layer cycle. `dreamvm-bif-traits` already
/// depends on `dreamvm-error`, so placing the enum here avoids that cycle.
///
/// Each variant names the state needed to resume one family of higher-order
/// BIFs after its callback yields.
#[derive(Debug, Clone, PartialEq)]
pub enum ApplyFunContinuation {
    /// `maps:update_with/3` -- single fun call on the matched entry.
    ///
    /// Installed when the closure parks mid-call. On resume, the closure
    /// result becomes the new value at `idx` inside `pairs`, and the
    /// updated map is returned.
    MapsUpdateWith3 {
        /// The map's key-value pairs as a flat Vec (snapshot at BIF entry).
        pairs: Vec<(dreamvm_term::Term, dreamvm_term::Term)>,
        /// The matched key (already found; used for the resume splice).
        key: dreamvm_term::Term,
        /// Index into `pairs` for the matched entry.
        idx: usize,
    },
    /// `maps:update_with/4` -- single fun call on the matched entry (with
    /// default). Same resume shape as `MapsUpdateWith3`.
    MapsUpdateWith4 {
        /// The map's key-value pairs as a flat Vec (snapshot at BIF entry).
        pairs: Vec<(dreamvm_term::Term, dreamvm_term::Term)>,
        /// The matched key.
        key: dreamvm_term::Term,
        /// Index into `pairs` for the matched entry.
        idx: usize,
    },
    /// `ets:foldl/3` or `ets:foldr/3` -- loop over a pre-snapshotted object
    /// Vec. The registry borrow is released before fold entry, so the
    /// continuation owns the snapshot.
    EtsFold {
        /// Pre-snapshotted objects in traversal order (already oriented for
        /// `kind`; `next_idx` advances 0..objects.len()).
        objects: Vec<dreamvm_term::Term>,
        /// Index of the next object to pass to the closure.
        next_idx: usize,
        /// Current accumulator (updated after each successful closure call).
        acc: dreamvm_term::Term,
        /// The user-supplied fold fun term.
        fun_term: dreamvm_term::Term,
        /// Traversal direction (informational; objects are pre-ordered).
        kind: EtsFoldKind,
    },
    /// `lists:filtermap/2` -- single-list linear filter+map. `Fun(Elem)` is
    /// called once per element; the result (`false` / `true` / `{true, V}`)
    /// is scrutinised in the resume hook.
    ListsFiltermap {
        /// Source elements (snapshot at BIF entry).
        input: Vec<dreamvm_term::Term>,
        /// Next index to dispatch. The in-flight call is for `pending_elem`.
        next_idx: usize,
        /// Accumulated output.
        out: Vec<dreamvm_term::Term>,
        /// The `Elem` whose `Fun(Elem)` is in flight (needed for `true` /
        /// `{true, V}` arms on resume).
        pending_elem: dreamvm_term::Term,
        /// The user-supplied fun term.
        fun_term: dreamvm_term::Term,
    },
    /// `lists:zipwith/3` -- two-list element-wise map. `Fun(X, Y)` per index.
    ListsZipwith {
        /// First input list (snapshot at BIF entry).
        xs: Vec<dreamvm_term::Term>,
        /// Second input list (same length as `xs`, checked at entry).
        ys: Vec<dreamvm_term::Term>,
        /// Next index to dispatch.
        next_idx: usize,
        /// Accumulated output.
        out: Vec<dreamvm_term::Term>,
        /// The user-supplied fun term.
        fun_term: dreamvm_term::Term,
    },
    /// `lists:zipwith3/4` -- three-list element-wise map. `Fun(X, Y, Z)`.
    ListsZipwith3 {
        /// First input list.
        xs: Vec<dreamvm_term::Term>,
        /// Second input list.
        ys: Vec<dreamvm_term::Term>,
        /// Third input list.
        zs: Vec<dreamvm_term::Term>,
        /// Next index to dispatch.
        next_idx: usize,
        /// Accumulated output.
        out: Vec<dreamvm_term::Term>,
        /// The user-supplied fun term.
        fun_term: dreamvm_term::Term,
    },
    /// `lists:merge/3` and `lists:umerge/3` -- two-pointer comparator merge.
    /// The comparator result is consumed on resume to decide the advance.
    ListsMerge {
        /// First pre-sorted list.
        a: Vec<dreamvm_term::Term>,
        /// Second pre-sorted list.
        b: Vec<dreamvm_term::Term>,
        /// Cursor into `a`.
        ai: usize,
        /// Cursor into `b`.
        bi: usize,
        /// Merged output so far (also the dedup source in the umerge phase).
        out: Vec<dreamvm_term::Term>,
        /// The ordering fun.
        fun_term: dreamvm_term::Term,
        /// `true` for `umerge/3` (dedup pass follows the merge); `false` for
        /// plain `merge/3`. Needed in the merge phase because the
        /// merge-vs-dedup transition happens on cursor exhaustion.
        dedup: bool,
        /// `Merge` for the two-pointer pass; `Dedup` for the umerge/3 dedup.
        phase: MergePhase,
    },
    /// `lists:sort/2`, `lists:usort/2`, `maps:iterator/2` (fun-order) --
    /// comparator merge-sort. The bottom-up control state is a single owned
    /// struct so the continuation enum stays readable.
    ListsSort {
        /// Bottom-up merge-sort control state + inner merge cursors.
        state: MergeSortState,
        /// The ordering fun.
        fun_term: dreamvm_term::Term,
        /// What to do once the sort completes.
        post: SortPost,
    },
    /// `maps:merge_with/3` -- combiner over colliding keys.
    MapsMergeWith {
        /// Result pairs (sorted), seeded with map1 + all non-colliding map2
        /// keys; `result[idx]` is spliced on each resume.
        result: Vec<(dreamvm_term::Term, dreamvm_term::Term)>,
        /// Pending collisions: `(idx_in_result, key, v1, v2)` in iteration
        /// order. The combiner is called `Fun(key, v1, v2)`.
        collisions: Vec<(
            usize,
            dreamvm_term::Term,
            dreamvm_term::Term,
            dreamvm_term::Term,
        )>,
        /// Next collision index to combine. The in-flight call is for
        /// `collisions[next_idx - 1]`.
        next_idx: usize,
        /// The combiner fun.
        fun_term: dreamvm_term::Term,
    },
    /// `maps:intersect_with/3` -- combiner over shared keys.
    MapsIntersectWith {
        /// Shared keys with both values: `(key, v1, v2)`, in sorted key order.
        shared: Vec<(dreamvm_term::Term, dreamvm_term::Term, dreamvm_term::Term)>,
        /// Next shared-key index to combine. The in-flight call is for
        /// `shared[next_idx - 1]`.
        next_idx: usize,
        /// Accumulated `(key, combined)` pairs (sorted key order).
        result: Vec<(dreamvm_term::Term, dreamvm_term::Term)>,
        /// The combiner fun.
        fun_term: dreamvm_term::Term,
    },
    /// `ssl:filter_cipher_suites/2` user-filter pipeline.
    SslFilterCipherSuites {
        /// Input suites in source order.
        suites: Vec<dreamvm_term::Term>,
        /// Suite whose filter callback is in flight.
        suite_idx: usize,
        /// Suites retained so far.
        kept: Vec<dreamvm_term::Term>,
        /// Ordered component filters, each with its callable fun term.
        filters: Vec<(SslFilterComponent, dreamvm_term::Term)>,
        /// Filter index following the in-flight callback.
        next_filter: usize,
    },
}

impl DedupState {
    /// Mutable references to every `Term` slot held in this dedup state, so a
    /// copying GC can trace and rewrite them. A parked `umerge`/`usort`
    /// continuation's survivor terms are live roots, corresponding to the
    /// saved NIF/BIF arguments in OTP's `setup_rootset`.
    pub fn term_roots_mut(&mut self) -> impl Iterator<Item = &mut dreamvm_term::Term> {
        self.result.iter_mut()
    }
}

impl MergeSortState {
    /// Mutable references to every `Term` slot held in the merge-sort control
    /// state (the `src` and `buf` working vectors).
    pub fn term_roots_mut(&mut self) -> impl Iterator<Item = &mut dreamvm_term::Term> {
        self.src.iter_mut().chain(self.buf.iter_mut())
    }
}

impl SortPost {
    fn visit_term_roots_mut<'a>(&'a mut self, visit: &mut impl FnMut(&'a mut dreamvm_term::Term)) {
        match self {
            SortPost::Plain | SortPost::Usort(None) => {}
            SortPost::Usort(Some(dedup)) => {
                for term in dedup.term_roots_mut() {
                    visit(term);
                }
            }
            SortPost::MapsIterator { map } => visit(map),
        }
    }
}

impl ApplyFunContinuation {
    /// Exact immutable count of slots visited by
    /// [`Self::visit_term_roots_mut`].
    ///
    /// Count and enumeration are one contract over the same exhaustive enum.
    /// The scheduler snapshots this value for capacity planning and rejects a
    /// collection if the later single mutable enumeration disagrees.
    ///
    /// # Panics
    ///
    /// Panics if the combined retained collections cannot be represented by a
    /// `usize`. Such a continuation cannot fit in the supported address space.
    pub fn term_root_count(&self) -> usize {
        fn sum(parts: impl IntoIterator<Item = usize>) -> usize {
            parts
                .into_iter()
                .try_fold(0usize, usize::checked_add)
                .expect("apply-fun term root count overflowed")
        }

        match self {
            Self::MapsUpdateWith3 { pairs, .. } | Self::MapsUpdateWith4 { pairs, .. } => sum([
                pairs.len().checked_mul(2).expect("root count overflowed"),
                1,
            ]),
            Self::EtsFold { objects, .. } => sum([objects.len(), 2]),
            Self::ListsFiltermap { input, out, .. } => sum([input.len(), out.len(), 2]),
            Self::ListsZipwith { xs, ys, out, .. } => sum([xs.len(), ys.len(), out.len(), 1]),
            Self::ListsZipwith3 {
                xs, ys, zs, out, ..
            } => sum([xs.len(), ys.len(), zs.len(), out.len(), 1]),
            Self::ListsMerge {
                a, b, out, phase, ..
            } => {
                let dedup = match phase {
                    MergePhase::Merge => 0,
                    MergePhase::Dedup(state) => state.result.len(),
                };
                sum([a.len(), b.len(), out.len(), 1, dedup])
            }
            Self::ListsSort { state, post, .. } => {
                let post = match post {
                    SortPost::Plain | SortPost::Usort(None) => 0,
                    SortPost::Usort(Some(state)) => state.result.len(),
                    SortPost::MapsIterator { .. } => 1,
                };
                sum([state.src.len(), state.buf.len(), 1, post])
            }
            Self::MapsMergeWith {
                result, collisions, ..
            } => sum([
                result.len().checked_mul(2).expect("root count overflowed"),
                collisions
                    .len()
                    .checked_mul(3)
                    .expect("root count overflowed"),
                1,
            ]),
            Self::MapsIntersectWith { shared, result, .. } => sum([
                shared.len().checked_mul(3).expect("root count overflowed"),
                result.len().checked_mul(2).expect("root count overflowed"),
                1,
            ]),
            Self::SslFilterCipherSuites {
                suites,
                kept,
                filters,
                ..
            } => sum([suites.len(), kept.len(), filters.len()]),
        }
    }

    /// Visit every mutable `Term` slot a parked higher-order-BIF continuation
    /// holds live across a scheduler slot (its input snapshots, accumulator,
    /// fun term, and the work-in-progress output).
    ///
    /// Under the copying collector these are GC roots: the continuation
    /// outlives the slot that parked it, so any cons spine it references would
    /// be reclaimed by a collection between park and resume unless the trace
    /// reaches it here. This is OTP's "any NIF/BIF saved arguments" rootset
    /// entry (`erl_gc.c` `setup_rootset` -- NIF trap state is rooted via
    /// `erts_setup_nif_export_rootset`). The visitor keeps heterogeneous enum
    /// shapes allocation-free during collector root-set construction.
    pub fn visit_term_roots_mut<'a>(
        &'a mut self,
        mut visit: impl FnMut(&'a mut dreamvm_term::Term),
    ) {
        match self {
            ApplyFunContinuation::MapsUpdateWith3 { pairs, key, .. }
            | ApplyFunContinuation::MapsUpdateWith4 { pairs, key, .. } => {
                for (pair_key, value) in pairs {
                    visit(pair_key);
                    visit(value);
                }
                visit(key);
            }
            ApplyFunContinuation::EtsFold {
                objects,
                acc,
                fun_term,
                ..
            } => {
                for object in objects {
                    visit(object);
                }
                visit(acc);
                visit(fun_term);
            }
            ApplyFunContinuation::ListsFiltermap {
                input,
                out,
                pending_elem,
                fun_term,
                ..
            } => {
                for term in input {
                    visit(term);
                }
                for term in out {
                    visit(term);
                }
                visit(pending_elem);
                visit(fun_term);
            }
            ApplyFunContinuation::ListsZipwith {
                xs,
                ys,
                out,
                fun_term,
                ..
            } => {
                for term in xs {
                    visit(term);
                }
                for term in ys {
                    visit(term);
                }
                for term in out {
                    visit(term);
                }
                visit(fun_term);
            }
            ApplyFunContinuation::ListsZipwith3 {
                xs,
                ys,
                zs,
                out,
                fun_term,
                ..
            } => {
                for term in xs {
                    visit(term);
                }
                for term in ys {
                    visit(term);
                }
                for term in zs {
                    visit(term);
                }
                for term in out {
                    visit(term);
                }
                visit(fun_term);
            }
            ApplyFunContinuation::ListsMerge {
                a,
                b,
                out,
                fun_term,
                phase,
                ..
            } => {
                for term in a {
                    visit(term);
                }
                for term in b {
                    visit(term);
                }
                for term in out {
                    visit(term);
                }
                visit(fun_term);
                if let MergePhase::Dedup(dedup) = phase {
                    for term in dedup.term_roots_mut() {
                        visit(term);
                    }
                }
            }
            ApplyFunContinuation::ListsSort {
                state,
                fun_term,
                post,
            } => {
                for term in state.term_roots_mut() {
                    visit(term);
                }
                visit(fun_term);
                post.visit_term_roots_mut(&mut visit);
            }
            ApplyFunContinuation::MapsMergeWith {
                result,
                collisions,
                fun_term,
                ..
            } => {
                for (key, value) in result {
                    visit(key);
                    visit(value);
                }
                for (_, key, value1, value2) in collisions {
                    visit(key);
                    visit(value1);
                    visit(value2);
                }
                visit(fun_term);
            }
            ApplyFunContinuation::MapsIntersectWith {
                shared,
                result,
                fun_term,
                ..
            } => {
                for (key, value1, value2) in shared {
                    visit(key);
                    visit(value1);
                    visit(value2);
                }
                for (key, value) in result {
                    visit(key);
                    visit(value);
                }
                visit(fun_term);
            }
            ApplyFunContinuation::SslFilterCipherSuites {
                suites,
                kept,
                filters,
                ..
            } => {
                for suite in suites {
                    visit(suite);
                }
                for suite in kept {
                    visit(suite);
                }
                for (_, fun) in filters {
                    visit(fun);
                }
            }
        }
    }

    /// Deep-copy every `Term` this continuation holds into heap-independent,
    /// off-heap storage.
    ///
    /// A parked higher-order BIF continuation outlives the slot that built it
    /// and can survive several collections while the user closure runs. Its
    /// snapshots are word copies that share the originating process's arena
    /// cells. Rooting one copy is insufficient because the interpreter and
    /// scheduler hold separate continuation copies whose cells may still point
    /// into a reclaimed young slab. Detaching once at park time makes every
    /// saved term independent of later process-heap movement. This follows the
    /// same boundary rule as closure results, spawn arguments, timers, trap
    /// results, and signals. Copying an already-off-heap term remains safe.
    #[cfg(feature = "unsafe-arena")]
    pub fn detach_off_heap(&mut self) {
        let mut off = dreamvm_term::Arena::off_heap();
        self.visit_term_roots_mut(|slot| {
            *slot = slot.copy_into(&mut off);
        });
    }
}

/// How a higher-order BIF's staged callback enters the next scheduler slot.
///
/// Bytecode callbacks carry their module-local entry IP. A native callback is
/// staged whenever its static registry entry resolves; the interpreter
/// transitions it to `NativeInFlight` before invoking the ordinary MFA
/// dispatcher so a parked or yielding body cannot be dispatched twice.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub enum ApplyFunExecution {
    /// Run a BEAM closure from its resolved instruction pointer.
    Bytecode {
        /// Module-local closure entry IP.
        entry_ip: usize,
    },
    /// A selected BEAM closure whose call event must settle before entry.
    ///
    /// The callback arguments and captured environment already occupy the
    /// process's ordinary X-register roots. This rootless coordinate delays
    /// only the sentinel, instruction pointer, and body until the scheduler
    /// has published the exact call event.
    #[cfg(feature = "term-heap-kernel-migration")]
    BytecodeTracePending {
        /// Module-local closure entry IP.
        entry_ip: usize,
    },
    /// Dispatch a resolved static native external fun exactly once.
    NativePending {
        /// Resolved immutable BIF-table handle.
        bif: dreamvm_term::BifRef,
        /// Callback arity and live X-register argument count.
        arity: u32,
    },
    /// Dispatch one external MFA selected by a native higher-order BIF.
    ///
    /// The native BIF has advanced its typed continuation, but the callback has
    /// not entered the shared MFA dispatcher yet. The original fun and ordered
    /// arguments remain rooted here so a wrapper-load or activation retry can
    /// restore the exact call without replaying the BIF.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    ExternalMfaPending {
        /// Target module extracted from the external fun.
        module: dreamvm_term::AtomIndex,
        /// Target function extracted from the external fun.
        function: dreamvm_term::AtomIndex,
        /// Original external-fun term supplied to the higher-order BIF.
        fun_term: dreamvm_term::Term,
        /// Exact callback arguments in call order.
        args: Vec<dreamvm_term::Term>,
    },
    /// The native body has been invoked; only its completion may resume.
    NativeInFlight,
    /// Old-generation callable admission is waiting for a purge terminal.
    /// The original call is retained here so slot entry can re-resolve it
    /// before consuming the trap-result placeholder in X0.
    AdmissionPending {
        /// Original fun term supplied to the higher-order BIF.
        fun_term: dreamvm_term::Term,
        /// Exact callback arguments supplied by that BIF iteration.
        args: Vec<dreamvm_term::Term>,
    },
    /// A stock-handler external fun is waiting for its defining module's
    /// autoload terminal before callback entry.
    ///
    /// Unlike a direct call, the native higher-order BIF that selected this
    /// callback has already advanced its own typed continuation. Retaining the
    /// original fun and ordered arguments here lets the interpreter re-resolve
    /// that one callback without replaying the BIF or using a sentinel value as
    /// an instruction pointer.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    ExternalAutoloadPending {
        /// Module joined through the scheduler's shared autoload coordinator.
        target_module: dreamvm_term::AtomIndex,
        /// Original external-fun term supplied to the higher-order BIF.
        fun_term: dreamvm_term::Term,
        /// Exact callback arguments in call order.
        args: Vec<dreamvm_term::Term>,
    },
}

impl ApplyFunExecution {
    /// Visit every collectable term retained by a pending callback retry.
    pub fn visit_term_roots_mut<'a>(
        &'a mut self,
        mut visit: impl FnMut(&'a mut dreamvm_term::Term),
    ) {
        match self {
            Self::AdmissionPending { fun_term, args } => {
                visit(fun_term);
                for arg in args {
                    visit(arg);
                }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::ExternalMfaPending { fun_term, args, .. }
            | Self::ExternalAutoloadPending { fun_term, args, .. } => {
                visit(fun_term);
                for arg in args {
                    visit(arg);
                }
            }
            Self::Bytecode { .. } | Self::NativePending { .. } | Self::NativeInFlight => {}
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::BytecodeTracePending { .. } => {}
        }
    }

    /// Detach pending callback terms before a slot-boundary arena collection.
    #[cfg(feature = "unsafe-arena")]
    pub fn detach_off_heap(&mut self) {
        let mut off = dreamvm_term::Arena::off_heap();
        self.visit_term_roots_mut(|slot| {
            *slot = slot.copy_into(&mut off);
        });
    }
}

/// The interpreter's outcome protocol for native BIF dispatch.
///
/// This is the legacy dispatch-entry return type: the per-arity shim the
/// `#[bif]` macro emits returns it directly, and `BifTable::dispatch` forwards
/// it to the interpreter and JIT dispatch sites. The synchronous raise path is the
/// [`Except`](Self::Except) variant, so dispatch matches one exhaustive
/// protocol rather than an outer `Result` around an inner enum.
///
/// Application code does not match this protocol directly. `#[bif]` shims and
/// runtime trap helpers construct it; [`ApplyFunCall`](Self::ApplyFunCall) and
/// [`AwaitMailbox`](Self::AwaitMailbox) are interpreter mechanisms.
///
/// `Debug` is implemented manually because the `Trap` variant holds a boxed
/// future that is not `Debug`. The type deliberately does not implement
/// `Clone` because a trap future is live, single-owner state.
///
/// The type remains `pub` because dispatch crosses crate boundaries, but it is
/// kept out of the application facade and stability inventory.
#[doc(hidden)]
pub enum NativeOutcome {
    /// BIF produced a value normally.
    Return(dreamvm_term::Term),
    /// BIF raised. Folds the error path that used to be the outer
    /// `Result::Err(Exception)` into the protocol, so a dispatch site matches
    /// one exhaustive enum rather than an outer `Result` around an inner one.
    /// The macro shim maps an inner-body `Err(exc)` to this variant.
    Except(Exception),
    /// BIF cannot complete synchronously; hand the future to the dispatcher.
    ///
    /// Resolves to `Result<Term, Exception>` so async errors can inject an
    /// exception at resume. The dispatcher routes it through
    /// `InterpError::Trapped { future }` -> `Process.pending_trap`; BIF bodies
    /// emit it via `trap_io`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Trap(
        std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<dreamvm_term::Term, Exception>>
                    + Send
                    + 'static,
            >,
        >,
    ),
    /// BIF cannot complete synchronously; hand the owned completion future to
    /// the dispatcher.
    #[cfg(feature = "term-heap-kernel-migration")]
    Trap(TrapFuture),
    /// Internal CPU-work continuation. Unlike [`Self::Trap`], this does not
    /// park on an executor or represent I/O: the process stays runnable and
    /// the scheduler resumes one bounded slice on a later turn.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[doc(hidden)]
    Yielding(Box<dyn YieldingBifContinuation>),
    /// Internal selected CPU-work admission. The start recipe contains only
    /// scalar or host-owned state and names its initial process values through
    /// [`YieldingRootSeed`]. The interpreter mints resident root IDs before it
    /// publishes the continuation wrapper.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    Yielding(YieldingBifStart),
    /// Internal: a higher-order BIF set up
    /// closure entry on the process and wants the dispatcher to run the closure
    /// body through the normal preemptible dispatch loop, resuming the HO BIF
    /// with the closure's result. The continuation carries the HO BIF's
    /// iteration state. Emitted by the lists/maps/ETS higher-order BIFs, not by
    /// application code.
    #[doc(hidden)]
    ApplyFunCall {
        /// The HO BIF's saved iteration state. Installed on
        /// the interpreter's `pending_apply_fun` stack by the dispatcher; consumed at
        /// `APPLY_FUN_RETURN_SENTINEL` pop to re-invoke the HO BIF's resume
        /// hook with the closure's result.
        cont: ApplyFunContinuation,
        /// Staged bytecode or native callback entry.
        execution: ApplyFunExecution,
    },
    /// The native selective-receive seam: a native call that parks
    /// awaiting a mailbox message whose term carries one of the watched refs at
    /// a fixed position. The dispatcher installs the [`MailboxAwait`] spec as
    /// `Process::mailbox_await` state, sets `trap_wants_mailbox`, and parks the
    /// caller `TrapWaiting`; `Process::wake_eligible()` and
    /// `trap_wants_mailbox` cover the arrival wakes, and slot-entry resolution
    /// scans the inbox and writes the matched message (or `timeout`) into
    /// `X[0]`. The await is state on the process, not a boxed future: a
    /// `Send + 'static` trap future cannot borrow the process's `Inbox` (owned
    /// by the table, polled under a `&mut proc` borrow), so the outer `Trap`
    /// sketch cannot be literal for a mailbox scan.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    AwaitMailbox(MailboxAwait),
}

/// One completed slice of a process-owned yielding BIF.
///
/// `reductions` describes work that has already happened in this slice. The
/// interpreter charges it before either yielding again or exposing the final
/// value/exception, so unfinished work is never billed speculatively.
#[doc(hidden)]
pub enum YieldingBifStep {
    /// More CPU work remains; keep the continuation on the process and put the
    /// process back on its run queue.
    Yielded { reductions: u32 },
    /// The native call finished in this slice.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Complete {
        result: Result<dreamvm_term::Term, Exception>,
        reductions: u32,
    },
    /// The native call atomically published its selected return or exception.
    #[cfg(feature = "term-heap-kernel-migration")]
    Complete { reductions: u32 },
    /// The selected continuation completed every process-root projection and
    /// transferred plain host sources into one cancellable async trap.
    #[cfg(feature = "term-heap-kernel-migration")]
    Trap { future: TrapFuture, reductions: u32 },
}

/// Opaque identity of one process-resident root retained by a yielding BIF.
///
/// The identity is inert outside the exact resident wrapper that minted it.
/// It carries no execution word, address, heap identity, or projection
/// capability. Slot and wrapper generations prevent stale IDs from naming a
/// later occupant of the same slab slot.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct YieldingRootId {
    wrapper_generation: core::num::NonZeroU64,
    slot_index: usize,
    slot_generation: core::num::NonZeroU64,
}

/// Opaque identity of one process-resident immutable map snapshot.
///
/// The identity is valid only in the resident wrapper that admitted the
/// snapshot. The owning process separately retains its exact map root,
/// physical checkpoint, traversal direction, and output role.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct YieldingMapSnapshotId {
    wrapper_generation: core::num::NonZeroU64,
    slot_index: usize,
    slot_generation: core::num::NonZeroU64,
}

/// Source of one initial root in a newly admitted yielding continuation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingRootSeed {
    /// Retain one argument from the exact native call's argument cohort.
    Argument(usize),
    /// Mint the exact resident owner's inert nil word.
    Nil,
}

/// Admission recipe for one process-owned immutable map snapshot.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YieldingMapSnapshotSeed {
    map_root_index: usize,
    direction: YieldingMapSnapshotDirection,
    role: YieldingMapSnapshotRole,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingMapSnapshotSeed {
    #[must_use]
    pub const fn new(
        map_root_index: usize,
        direction: YieldingMapSnapshotDirection,
        role: YieldingMapSnapshotRole,
    ) -> Self {
        Self {
            map_root_index,
            direction,
            role,
        }
    }

    #[must_use]
    pub const fn map_root_index(self) -> usize {
        self.map_root_index
    }

    #[must_use]
    pub const fn direction(self) -> YieldingMapSnapshotDirection {
        self.direction
    }

    #[must_use]
    pub const fn role(self) -> YieldingMapSnapshotRole {
        self.role
    }
}

/// Scalar/host-owned recipe for admitting one selected yielding BIF.
///
/// Implementations contain no process word, detached term, heap owner, or
/// root capability. The interpreter first resolves every declared seed into
/// an unpublished resident slab, then lends the resulting opaque IDs to the
/// consuming `bind` call. A rejected bind publishes neither slab nor
/// continuation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub trait YieldingBifSeed: 'static {
    /// Exact number of initial roots requested by this recipe.
    fn root_seed_count(&self) -> usize;

    /// Return one root source. Every index below [`Self::root_seed_count`]
    /// must return `Some`; later indices must return `None`.
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed>;

    /// Exact number of immutable map snapshots requested by this recipe.
    fn map_snapshot_seed_count(&self) -> usize {
        0
    }

    /// Return one map snapshot declaration.
    fn map_snapshot_seed(&self, _index: usize) -> Option<YieldingMapSnapshotSeed> {
        None
    }

    /// Consume the recipe after all declared roots have been minted.
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure>;
}

/// Move-only unpublished admission for one selected yielding BIF.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a yielding admission must be installed or retired"]
pub struct YieldingBifStart {
    seed: Box<dyn YieldingBifSeed>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifStart {
    /// Wrap one scalar/host-owned admission recipe.
    pub fn new(seed: impl YieldingBifSeed) -> Self {
        Self {
            seed: Box::new(seed),
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Exact initial root count, used for fallible slab preparation.
    #[must_use]
    pub fn root_seed_count(&self) -> usize {
        self.seed.root_seed_count()
    }

    /// Borrow one declared initial root source.
    #[must_use]
    pub fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        self.seed.root_seed(index)
    }

    /// Exact immutable map snapshot count, used for fallible preparation.
    #[must_use]
    pub fn map_snapshot_seed_count(&self) -> usize {
        self.seed.map_snapshot_seed_count()
    }

    /// Borrow one declared immutable map snapshot recipe.
    #[must_use]
    pub fn map_snapshot_seed(&self, index: usize) -> Option<YieldingMapSnapshotSeed> {
        self.seed.map_snapshot_seed(index)
    }

    /// Consume the admission after the interpreter minted every root ID.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the recipe rejects the minted
    /// root cohort.
    pub fn bind(
        self,
        roots: &[YieldingRootId],
        map_snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        self.seed.bind(roots, map_snapshots)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingRootId {
    /// Mint one root identity from the private resident slab.
    ///
    /// This is not a general constructor. The selected interpreter resident
    /// wrapper is the sole production caller and validates every later use
    /// against the same three coordinates.
    #[doc(hidden)]
    #[must_use]
    pub const fn from_resident_parts(
        wrapper_generation: core::num::NonZeroU64,
        slot_index: usize,
        slot_generation: core::num::NonZeroU64,
    ) -> Self {
        Self {
            wrapper_generation,
            slot_index,
            slot_generation,
        }
    }

    /// Return the coordinates to the private resident slab.
    ///
    /// No semantic consumer may inspect these values. They exist solely to
    /// let the interpreter validate an ID without giving `dreamvm-error` a
    /// dependency on the concrete resident owner.
    #[doc(hidden)]
    #[must_use]
    pub const fn resident_parts(self) -> (core::num::NonZeroU64, usize, core::num::NonZeroU64) {
        (
            self.wrapper_generation,
            self.slot_index,
            self.slot_generation,
        )
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingMapSnapshotId {
    /// Mint one snapshot identity from the private resident wrapper.
    #[doc(hidden)]
    #[must_use]
    pub const fn from_resident_parts(
        wrapper_generation: core::num::NonZeroU64,
        slot_index: usize,
        slot_generation: core::num::NonZeroU64,
    ) -> Self {
        Self {
            wrapper_generation,
            slot_index,
            slot_generation,
        }
    }

    /// Return coordinates for validation by the private resident wrapper.
    #[doc(hidden)]
    #[must_use]
    pub const fn resident_parts(self) -> (core::num::NonZeroU64, usize, core::num::NonZeroU64) {
        (
            self.wrapper_generation,
            self.slot_index,
            self.slot_generation,
        )
    }
}

/// Structural result of classifying one retained root as a list cell.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingListCell {
    /// The root is `[]` and remains unchanged.
    Nil,
    /// The root was a cons. Its slot now contains the tail and `head` names a
    /// newly retained root containing the head.
    Cons { head: YieldingRootId },
    /// The root is neither `[]` nor a cons and remains unchanged.
    Improper,
}

/// BEAM equality relation used by a yielding continuation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingEquality {
    /// Exact equality (`=:=`).
    Exact,
    /// Arithmetic-equivalent equality (`==`).
    Equivalent,
}

/// BEAM semantic relation advanced by one bounded yielding continuation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingSemanticPurpose {
    /// Exact equality (`=:=`).
    ExactEquality,
    /// Arithmetic-equivalent equality (`==`).
    EquivalentEquality,
    /// Arithmetic term order used by `<`, `>`, `=<`, and `>=`.
    ArithmeticOrder,
}

/// Completed result of one yielding semantic pair operation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingSemanticResult {
    Equality(bool),
    Ordering(core::cmp::Ordering),
}

/// Progress from one bounded yielding semantic pair operation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingSemanticStep {
    Pending {
        reductions: u32,
    },
    Ready {
        result: YieldingSemanticResult,
        reductions: u32,
    },
}

/// OTP portable-hash algorithm advanced by one selected continuation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingPortableHashAlgorithm {
    /// `erlang:phash2/1,2`.
    Hash2,
    /// Legacy `erlang:phash/2`.
    Legacy,
}

/// Progress from one bounded resident portable-hash slice.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingPortableHashStep {
    /// More source work or allocation-only retry remains at the same site.
    Pending { reductions: u32 },
    /// The source contains a value family with no OTP portable hash.
    Badarg { reductions: u32 },
    /// The complete full-width OTP hash is ready.
    Ready { hash: u32, reductions: u32 },
}

/// ETF atom/float tag generation selected by one yielding encode.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum YieldingEtfMinorVersion {
    V0,
    V1,
    #[default]
    V2,
}

/// Scalar options retained by a selected yielding ETF encoder.
///
/// Source values and traversal children remain in the process-owned yielding
/// root slab. This value deliberately carries no term or VM authority.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct YieldingEtfEncodeOptions {
    pub minor_version: YieldingEtfMinorVersion,
    pub compression: Option<u8>,
    pub deterministic: bool,
    pub local: bool,
}

/// Scalar options retained by a selected yielding ETF decoder.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YieldingEtfDecodeOptions {
    pub safe: bool,
    pub used: bool,
    pub max_term_depth: u32,
    pub max_term_size: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Default for YieldingEtfDecodeOptions {
    fn default() -> Self {
        Self {
            safe: false,
            used: false,
            max_term_depth: u32::MAX,
            max_term_size: 32 * 1024 * 1024,
        }
    }
}

/// One rootless ETF identity projection from a retained resident root.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum YieldingEtfIdentity {
    Reference(dreamvm_term::Ref),
    MagicReference {
        reference: dreamvm_term::Ref,
        payload: dreamvm_term::MagicPayload,
    },
    Port(dreamvm_term::Port),
    Pid(dreamvm_term::Pid),
}

/// Admission policy for one selected ETF atom or export effect.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingEtfAdmission {
    ExistingOnly,
    ActiveOnly,
    Admit,
}

/// Direction through one exact resident map snapshot.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotDirection {
    Forward,
    Reverse,
}

/// Exact list element requested from one resident map snapshot step.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotRole {
    Association,
    Key,
    Value,
}

/// Scalar progress from one method-atomic resident map snapshot step.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotStep {
    /// The source-free schedule advanced but no map entry was published yet.
    Pending {
        reductions: usize,
    },
    End,
    Advanced {
        has_more: bool,
    },
}

/// Destination of one prepared yielding-BIF term build.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingBuildTarget {
    /// Atomically replace one retained root slot.
    Retained(YieldingRootId),
    /// Atomically publish the built term as this BIF's return value.
    Return,
}

/// Typed prepublication rejection from one yielding-resume operation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingResumeFailure {
    /// A stale, foreign, released, or malformed root ID was supplied.
    InvalidRoot,
    /// Root-slot, planner, or heap scratch allocation failed.
    Allocation,
    /// The nonwrapping resident wrapper generation space is exhausted.
    GenerationExhausted,
    /// The scheduler's complete resident root inventory was rejected.
    RootInventory,
    /// A semantic projection encountered malformed owner storage.
    Projection,
    /// The requested term graph could not be prepared or installed.
    Build,
    /// A terminal operation was attempted more than once.
    AlreadyTerminal,
    /// The object-safe backend violated a scoped callback law.
    BackendInvariant,
}

/// Object-safe receiver for one destination-scoped resident binary window.
///
/// The destination may invoke this visitor exactly once when it reports an
/// available window. The byte slice cannot escape the call.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub trait YieldingBinaryWindowVisitor {
    /// Observe one exact resident byte window.
    fn visit(&mut self, bytes: &[u8]);
}

/// Object-safe receiver for two destination-scoped resident binary windows.
///
/// The destination may invoke this visitor exactly once when both windows are
/// available. Neither byte slice can escape the call.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub trait YieldingBinaryWindowPairVisitor {
    /// Observe two exact resident byte windows together.
    fn visit(&mut self, left: &[u8], right: &[u8]);
}

/// Scheduler-owned operations for one bounded yielding slice.
///
/// The implementation joins the exact resident root slab, process heap,
/// complete scheduler RootInventory, atom authority, and unpublished result
/// partition. Every mutating method is method-atomic. It either commits all
/// changed roots and policy state or leaves them byte-for-byte unchanged.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub trait YieldingResumeDestination {
    /// Classify a retained list root. A cons result atomically advances the
    /// source slot to its tail and retains its head in a fresh slab slot.
    fn pop_list_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingListCell, YieldingResumeFailure>;

    /// Return the arity of a retained tuple, or `None` for a non-tuple.
    fn tuple_arity(
        &mut self,
        tuple: YieldingRootId,
    ) -> Result<Option<usize>, YieldingResumeFailure>;

    /// Retain one tuple element in a newly reserved root slot.
    fn retain_tuple_element(
        &mut self,
        tuple: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure>;

    /// Retain a second identity for one currently occupied root slot.
    fn retain_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingRootId, YieldingResumeFailure>;

    /// Release one retained root. Release never allocates.
    fn release_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure>;

    /// Compare two retained roots using one BEAM equality relation.
    fn roots_equal(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
        relation: YieldingEquality,
    ) -> Result<bool, YieldingResumeFailure>;

    /// Advance one source-free, GC-refreshable semantic comparison.
    fn advance_semantic_pair(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
        purpose: YieldingSemanticPurpose,
        work_budget: u32,
    ) -> Result<YieldingSemanticStep, YieldingResumeFailure> {
        let _ = (left, right, purpose, work_budget);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Read one portable-hash range from an exact retained integer root.
    fn portable_hash_range(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Advance one bounded portable hash over the exact retained source.
    fn advance_portable_hash(
        &mut self,
        source: YieldingRootId,
        algorithm: YieldingPortableHashAlgorithm,
        work_budget: u32,
    ) -> Result<YieldingPortableHashStep, YieldingResumeFailure> {
        let _ = (source, algorithm, work_budget);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project the BEAM-visible family of one retained ETF source.
    fn etf_term_class(
        &mut self,
        root: YieldingRootId,
    ) -> Result<dreamvm_term::LexicalTermClass, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one canonical reference, MagicRef, port, or PID identity.
    fn etf_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<YieldingEtfIdentity>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one rootless callable header.
    fn etf_fun_header(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermFunHeader>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Retain one captured fun environment value in a fresh slab slot.
    fn retain_etf_fun_environment(
        &mut self,
        root: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        let _ = (root, index);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one rootless native-record header.
    fn etf_native_record_header(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermNativeRecordHeader>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Retain one native-record value in definition order.
    fn retain_etf_native_record_value(
        &mut self,
        root: YieldingRootId,
        field: &erly_symbols::Atom,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        let _ = (root, field);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Return the exact significant bit width of a binary or bitstring.
    fn etf_bitstring_len(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Copy one bounded, left-aligned bit chunk into a host scalar.
    fn etf_bitstring_chunk(
        &mut self,
        root: YieldingRootId,
        bit_offset: u64,
        width: u8,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        let _ = (root, bit_offset, width);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Retain one inert nil root for a purpose-local resident accumulator.
    fn retain_etf_nil_root(&mut self) -> Result<YieldingRootId, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Clone the canonical VM identity domain used by this resident process.
    fn etf_identity_domain(
        &mut self,
    ) -> Result<dreamvm_term::VmIdentityDomain, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Resolve one ordered decoder atom effect under scheduler authority.
    fn resolve_etf_atom(
        &mut self,
        atom: &erly_symbols::Atom,
        admission: YieldingEtfAdmission,
    ) -> Result<bool, YieldingResumeFailure> {
        let _ = (atom, admission);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Resolve one ordered decoder export effect under code authority.
    fn resolve_etf_export(
        &mut self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
        admission: YieldingEtfAdmission,
    ) -> Result<bool, YieldingResumeFailure> {
        let _ = (module, function, arity, admission);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Recover one live same-VM MagicRef payload under identity authority.
    fn recover_etf_magic(
        &mut self,
        reference: &dreamvm_term::Ref,
    ) -> Result<Option<dreamvm_term::MagicPayload>, YieldingResumeFailure> {
        let _ = reference;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Publish one ordered MagicRef recovery association under scheduler
    /// authority.
    fn save_etf_magic_reference(
        &mut self,
        reference: &dreamvm_term::Ref,
        payload: &dreamvm_term::MagicPayload,
    ) -> Result<bool, YieldingResumeFailure> {
        let _ = (reference, payload);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Hash one retained root using BEAM exact term semantics.
    fn root_hash(&mut self, root: YieldingRootId) -> Result<u64, YieldingResumeFailure>;

    /// Return the exact byte length of a whole-byte resident binary view.
    fn binary_len(&mut self, root: YieldingRootId) -> Result<Option<usize>, YieldingResumeFailure>;

    /// Copy one exact byte window without exposing resident backing.
    fn copy_binary_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        destination: &mut [u8],
    ) -> Result<bool, YieldingResumeFailure>;

    /// Lend one exact byte window without exposing resident backing.
    fn visit_binary_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        len: usize,
        visitor: &mut dyn YieldingBinaryWindowVisitor,
    ) -> Result<bool, YieldingResumeFailure> {
        let _ = (root, start, len, visitor);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Lend two exact byte windows without exposing resident backing.
    fn visit_binary_window_pair(
        &mut self,
        left: YieldingRootId,
        left_start: usize,
        right: YieldingRootId,
        right_start: usize,
        len: usize,
        visitor: &mut dyn YieldingBinaryWindowPairVisitor,
    ) -> Result<bool, YieldingResumeFailure> {
        let _ = (left, left_start, right, right_start, len, visitor);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one resident small integer into host scalar state.
    fn small_integer(&mut self, root: YieldingRootId)
    -> Result<Option<i64>, YieldingResumeFailure>;

    /// Project one retained integer or float into host-owned scalar state.
    fn number(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::RegionSetNumber>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one retained root as a canonical atom identity.
    fn atom_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<erly_symbols::Atom>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one retained opaque resource handle into host-owned identity.
    fn resource_ref(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::ResourceRef>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Detach one ordered retained-root cohort into canonical ownership.
    ///
    /// This operation is method-atomic. Rejection leaves every supplied root
    /// occupied and unchanged. Success releases those exact root slots only
    /// after the immutable cohort exists, so a yielding continuation can hand
    /// a completed semantic recipe to a scheduler purpose holder without
    /// storing a process word or replaying its traversal.
    fn take_owned_roots(
        &mut self,
        roots: &[YieldingRootId],
    ) -> Result<Vec<dreamvm_term::OwnedTerm>, YieldingResumeFailure> {
        let _ = roots;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically cons one Store-selected snapshot role onto a retained
    /// accumulator. The implementation publishes no owner or resident word.
    fn install_map_snapshot_step(
        &mut self,
        snapshot: YieldingMapSnapshotId,
        accumulator: YieldingRootId,
    ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure>;

    /// Transfer one retained map root into a dynamically opened snapshot.
    fn open_map_snapshot(
        &mut self,
        map: YieldingRootId,
        direction: YieldingMapSnapshotDirection,
        role: YieldingMapSnapshotRole,
    ) -> Result<Option<YieldingMapSnapshotId>, YieldingResumeFailure> {
        let _ = (map, direction, role);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Build one canonical map from retained key-value roots and replace the
    /// target. Success consumes every pair root; rejection preserves them.
    fn install_canonical_map(
        &mut self,
        target: YieldingRootId,
        pairs: &[(YieldingRootId, YieldingRootId)],
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (target, pairs);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically install one prepared graph using the supplied local root
    /// cohort as the plan's opaque ExistingRoot namespace.
    fn install_term_plan(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        local_roots: &[YieldingRootId],
        target: YieldingBuildTarget,
    ) -> Result<(), YieldingResumeFailure>;

    /// Atomically publish one retained root as the BIF's return value.
    fn install_return_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure>;

    /// Atomically install the canonical `badarg` resident exception.
    fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure>;

    /// Install one canonical `badarg` terminal with EEP-54 `badopt` cause.
    fn install_badopt(&mut self) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically install one canonical `error:system_limit` terminal.
    fn install_system_limit(&mut self) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically install one generic `error:Reason` resident exception.
    fn install_error_plan(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        local_roots: &[YieldingRootId],
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (plan, local_roots);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Install one exact streaming-hash private-NIF structured error.
    ///
    /// The destination must join the closed scalar kind to the retained
    /// private-NIF identity and original argument roots. No caller-supplied
    /// reason plan or frame metadata is accepted.
    fn install_crypto_hash_nif_error(
        &mut self,
        kind: CryptoHashNifErrorKind,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = kind;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically install `length/1`'s late improper-list `badarg`.
    ///
    /// The exception retains `original` in the synthetic
    /// `{erlang, length, [Original]}` top frame and installs
    /// `#{module => erl_erts_errors}` as its EEP-54 error information.
    fn install_length_badarg(
        &mut self,
        original: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure>;
}

/// Scheduler-observed terminal of one yielding-resume context.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingResumeTerminal {
    /// No return or exception has been published in this slice.
    Active,
    /// A terminal operation was attempted but did not commit.
    Failed,
    /// A normal BIF return was atomically published.
    Returned,
    /// A resident exception was atomically published.
    Raised,
}

/// Nonescaping destination scope for one bounded yielding-BIF slice.
///
/// The context is single-use and thread-bound. It exposes only opaque root
/// IDs and semantic operations. Neither a raw resident word nor a heap/root
/// owner can cross the callback.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct YieldingResumeContext<'resume> {
    destination: &'resume mut dyn YieldingResumeDestination,
    terminal: YieldingResumeTerminal,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'resume> YieldingResumeContext<'resume> {
    /// Bind the scheduler's exact resident destination for one slice.
    #[must_use]
    pub fn new(destination: &'resume mut dyn YieldingResumeDestination) -> Self {
        Self {
            destination,
            terminal: YieldingResumeTerminal::Active,
            _thread_bound: core::marker::PhantomData,
        }
    }

    fn require_active(&self) -> Result<(), YieldingResumeFailure> {
        if self.terminal == YieldingResumeTerminal::Active {
            Ok(())
        } else {
            Err(YieldingResumeFailure::AlreadyTerminal)
        }
    }

    /// Consume the context and expose its scheduler terminal latch.
    #[must_use]
    pub fn into_terminal(self) -> YieldingResumeTerminal {
        self.terminal
    }

    /// Classify and, for a cons, advance one retained list cursor.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root operation.
    pub fn pop_list_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingListCell, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.pop_list_root(source)
    }

    /// Return the arity of one retained tuple.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root operation.
    pub fn tuple_arity(
        &mut self,
        tuple: YieldingRootId,
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.tuple_arity(tuple)
    }

    /// Retain one tuple element in a fresh resident root slot.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination cannot retain the requested element.
    pub fn retain_tuple_element(
        &mut self,
        tuple: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_tuple_element(tuple, index)
    }

    /// Retain another root slot containing the same resident value.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination cannot retain the requested root.
    pub fn retain_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_root(source)
    }

    /// Release one retained root slot without allocation.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root identity.
    pub fn release_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.destination.release_root(root)
    }

    /// Compare two retained roots using one BEAM equality relation.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination cannot compare the supplied roots.
    pub fn roots_equal(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
        relation: YieldingEquality,
    ) -> Result<bool, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.roots_equal(left, right, relation)
    }

    /// Advance one bounded semantic comparison over two retained roots.
    pub fn advance_semantic_pair(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
        purpose: YieldingSemanticPurpose,
        work_budget: u32,
    ) -> Result<YieldingSemanticStep, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .advance_semantic_pair(left, right, purpose, work_budget)
    }

    /// Read a positive portable-hash range from one retained integer root.
    pub fn portable_hash_range(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.portable_hash_range(root)
    }

    /// Advance one bounded portable hash over the exact retained source.
    pub fn advance_portable_hash(
        &mut self,
        source: YieldingRootId,
        algorithm: YieldingPortableHashAlgorithm,
        work_budget: u32,
    ) -> Result<YieldingPortableHashStep, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .advance_portable_hash(source, algorithm, work_budget)
    }

    pub fn etf_term_class(
        &mut self,
        root: YieldingRootId,
    ) -> Result<dreamvm_term::LexicalTermClass, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_term_class(root)
    }

    pub fn etf_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<YieldingEtfIdentity>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_identity(root)
    }

    pub fn etf_fun_header(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermFunHeader>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_fun_header(root)
    }

    pub fn retain_etf_fun_environment(
        &mut self,
        root: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_etf_fun_environment(root, index)
    }

    pub fn etf_native_record_header(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermNativeRecordHeader>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_native_record_header(root)
    }

    pub fn retain_etf_native_record_value(
        &mut self,
        root: YieldingRootId,
        field: &erly_symbols::Atom,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_etf_native_record_value(root, field)
    }

    pub fn etf_bitstring_len(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_bitstring_len(root)
    }

    pub fn etf_bitstring_chunk(
        &mut self,
        root: YieldingRootId,
        bit_offset: u64,
        width: u8,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .etf_bitstring_chunk(root, bit_offset, width)
    }

    pub fn retain_etf_nil_root(&mut self) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_etf_nil_root()
    }

    pub fn etf_identity_domain(
        &mut self,
    ) -> Result<dreamvm_term::VmIdentityDomain, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_identity_domain()
    }

    pub fn resolve_etf_atom(
        &mut self,
        atom: &erly_symbols::Atom,
        admission: YieldingEtfAdmission,
    ) -> Result<bool, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.resolve_etf_atom(atom, admission)
    }

    pub fn resolve_etf_export(
        &mut self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
        admission: YieldingEtfAdmission,
    ) -> Result<bool, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .resolve_etf_export(module, function, arity, admission)
    }

    pub fn recover_etf_magic(
        &mut self,
        reference: &dreamvm_term::Ref,
    ) -> Result<Option<dreamvm_term::MagicPayload>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.recover_etf_magic(reference)
    }

    /// Publish one ordered MagicRef recovery association through the runtime
    /// identity authority.
    pub fn save_etf_magic_reference(
        &mut self,
        reference: &dreamvm_term::Ref,
        payload: &dreamvm_term::MagicPayload,
    ) -> Result<bool, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .save_etf_magic_reference(reference, payload)
    }

    /// Hash one retained root using BEAM exact term semantics.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination cannot hash the supplied root.
    pub fn root_hash(&mut self, root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.root_hash(root)
    }

    /// Return the byte length of one retained whole-byte binary view.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection.
    pub fn binary_len(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.binary_len(root)
    }

    /// Copy one exact retained binary byte window into host-owned scratch.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection. The destination buffer remains
    /// unchanged when the requested window is not available.
    pub fn copy_binary_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        destination: &mut [u8],
    ) -> Result<bool, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .copy_binary_window(root, start, destination)
    }

    /// Lend one exact resident binary byte window for this callback.
    ///
    /// The callback runs exactly once when the window is available and does
    /// not run for an unavailable window. A backend that violates either law
    /// is rejected as [`YieldingResumeFailure::BackendInvariant`].
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// destination rejects the root projection, or the destination violates
    /// the callback protocol.
    pub fn with_binary_window<R>(
        &mut self,
        root: YieldingRootId,
        start: usize,
        len: usize,
        read: impl for<'bytes> FnOnce(&'bytes [u8]) -> R,
    ) -> Result<Option<R>, YieldingResumeFailure> {
        self.require_active()?;

        struct Bridge<F, R> {
            read: Option<F>,
            result: Option<R>,
            repeated: bool,
        }

        impl<F, R> YieldingBinaryWindowVisitor for Bridge<F, R>
        where
            F: for<'bytes> FnOnce(&'bytes [u8]) -> R,
        {
            fn visit(&mut self, bytes: &[u8]) {
                let Some(read) = self.read.take() else {
                    self.repeated = true;
                    return;
                };
                self.result = Some(read(bytes));
            }
        }

        let mut bridge = Bridge {
            read: Some(read),
            result: None,
            repeated: false,
        };
        let available = self
            .destination
            .visit_binary_window(root, start, len, &mut bridge);
        match available {
            Ok(available) if !bridge.repeated && available == bridge.result.is_some() => {
                Ok(bridge.result)
            }
            Ok(_) => Err(YieldingResumeFailure::BackendInvariant),
            Err(error) if bridge.result.is_none() && !bridge.repeated => Err(error),
            Err(_) => Err(YieldingResumeFailure::BackendInvariant),
        }
    }

    /// Lend two exact resident binary windows for one callback.
    ///
    /// The callback runs exactly once when both windows are available and does
    /// not run when either is unavailable. A backend that violates either law
    /// is rejected as [`YieldingResumeFailure::BackendInvariant`]. The two
    /// roots may be the same.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// destination rejects either root projection, or the destination violates
    /// the callback protocol.
    pub fn with_binary_window_pair<R>(
        &mut self,
        left: YieldingRootId,
        left_start: usize,
        right: YieldingRootId,
        right_start: usize,
        len: usize,
        read: impl for<'bytes> FnOnce(&'bytes [u8], &'bytes [u8]) -> R,
    ) -> Result<Option<R>, YieldingResumeFailure> {
        self.require_active()?;

        struct Bridge<F, R> {
            read: Option<F>,
            result: Option<R>,
            repeated: bool,
        }

        impl<F, R> YieldingBinaryWindowPairVisitor for Bridge<F, R>
        where
            F: for<'bytes> FnOnce(&'bytes [u8], &'bytes [u8]) -> R,
        {
            fn visit(&mut self, left: &[u8], right: &[u8]) {
                let Some(read) = self.read.take() else {
                    self.repeated = true;
                    return;
                };
                self.result = Some(read(left, right));
            }
        }

        let mut bridge = Bridge {
            read: Some(read),
            result: None,
            repeated: false,
        };
        let available = self.destination.visit_binary_window_pair(
            left,
            left_start,
            right,
            right_start,
            len,
            &mut bridge,
        );
        match available {
            Ok(available) if !bridge.repeated && available == bridge.result.is_some() => {
                Ok(bridge.result)
            }
            Ok(_) => Err(YieldingResumeFailure::BackendInvariant),
            Err(error) if bridge.result.is_none() && !bridge.repeated => Err(error),
            Err(_) => Err(YieldingResumeFailure::BackendInvariant),
        }
    }

    /// Project one retained small integer into host scalar state.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection.
    pub fn small_integer(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<i64>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.small_integer(root)
    }

    /// Project one retained integer or float into host-owned scalar state.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection.
    pub fn number(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::RegionSetNumber>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.number(root)
    }

    /// Project one retained root as a canonical atom identity.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection.
    pub fn atom_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<erly_symbols::Atom>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.atom_identity(root)
    }

    /// Project one retained opaque resource handle.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the owner-joined resource projection.
    pub fn resource_ref(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::ResourceRef>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.resource_ref(root)
    }

    /// Consume an ordered retained-root cohort into canonical owned roles.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] without releasing any root when the
    /// destination cannot detach the complete cohort.
    pub fn take_owned_roots(
        &mut self,
        roots: &[YieldingRootId],
    ) -> Result<Vec<dreamvm_term::OwnedTerm>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.take_owned_roots(roots)
    }

    /// Advance one exact resident map snapshot and directly update the
    /// retained accumulator with the requested result role.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the snapshot or accumulator identity.
    pub fn advance_map_snapshot(
        &mut self,
        snapshot: YieldingMapSnapshotId,
        accumulator: YieldingRootId,
    ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .install_map_snapshot_step(snapshot, accumulator)
    }

    /// Transfer one retained map root into a dynamically opened snapshot.
    ///
    /// `Ok(None)` means the root is not a map. On `Ok(Some(_))`, the snapshot
    /// owns the root until its terminal advance or resident retirement.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// root is stale, or the destination cannot reserve snapshot state.
    pub fn open_map_snapshot(
        &mut self,
        map: YieldingRootId,
        direction: YieldingMapSnapshotDirection,
        role: YieldingMapSnapshotRole,
    ) -> Result<Option<YieldingMapSnapshotId>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.open_map_snapshot(map, direction, role)
    }

    /// Replace one retained target with a canonical map.
    ///
    /// Success consumes every pair root. Rejection leaves the target and the
    /// complete ordered pair cohort unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination cannot complete the canonical map transaction.
    pub fn replace_root_with_canonical_map(
        &mut self,
        target: YieldingRootId,
        pairs: &[(YieldingRootId, YieldingRootId)],
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.destination.install_canonical_map(target, pairs)
    }

    /// Prepare and install one graph into a retained root slot.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// graph build fails, or the destination rejects the atomic install.
    pub fn replace_root(
        &mut self,
        target: YieldingRootId,
        local_roots: &[YieldingRootId],
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(local_roots.len(), build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.destination
            .install_term_plan(plan, local_roots, YieldingBuildTarget::Retained(target))
    }

    /// Project one binary window and atomically replace a retained root with
    /// a graph prepared from its borrowed bytes.
    ///
    /// The build callback runs inside the lexical byte loan and produces only
    /// an owned semantic plan. The loan ends before the destination receives
    /// that plan through the existing retained-root installation transaction.
    /// `Ok(false)` means the requested window was unavailable and the callback
    /// did not run.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// destination rejects the source projection, the graph build fails, or
    /// the destination rejects the atomic retained-root installation. Every
    /// rejection leaves the target root unchanged.
    pub fn replace_root_from_binary_window(
        &mut self,
        source: YieldingRootId,
        start: usize,
        len: usize,
        target: YieldingRootId,
        local_roots: &[YieldingRootId],
        build: impl for<'bytes, 'build> FnOnce(
            &'bytes [u8],
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        )
            -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<bool, YieldingResumeFailure> {
        let local_root_count = local_roots.len();
        let plan = self.with_binary_window(source, start, len, move |bytes| {
            dreamvm_term::PreparedTermBuildPlan::build(local_root_count, move |builder, roots| {
                build(bytes, builder, roots)
            })
        })?;
        let Some(plan) = plan else {
            return Ok(false);
        };
        let plan = plan.map_err(|_| YieldingResumeFailure::Build)?;
        self.destination.install_term_plan(
            plan,
            local_roots,
            YieldingBuildTarget::Retained(target),
        )?;
        Ok(true)
    }

    /// Prepare and atomically publish one graph as the final BIF result.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// graph build fails, or the destination rejects the atomic publication.
    pub fn return_term(
        &mut self,
        local_roots: &[YieldingRootId],
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(local_roots.len(), build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.destination
            .install_term_plan(plan, local_roots, YieldingBuildTarget::Return)?;
        self.terminal = YieldingResumeTerminal::Returned;
        Ok(())
    }

    /// Atomically publish one already prepared destination-local build plan.
    pub fn return_prepared_term_plan(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_term_plan(plan, &[], YieldingBuildTarget::Return)
        {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Returned;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically publish one retained root as the final BIF result.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the atomic publication.
    pub fn return_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        self.destination.install_return_root(root)?;
        self.terminal = YieldingResumeTerminal::Returned;
        Ok(())
    }

    /// Atomically raise the canonical `badarg` exception.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the atomic exception publication.
    pub fn raise_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        self.destination.install_badarg()?;
        self.terminal = YieldingResumeTerminal::Raised;
        Ok(())
    }

    /// Atomically raise `badarg` with the canonical EEP-54 `badopt` cause.
    pub fn raise_badopt(&mut self) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        self.destination.install_badopt()?;
        self.terminal = YieldingResumeTerminal::Raised;
        Ok(())
    }

    /// Atomically raise `system_limit` from the current yielding BIF.
    pub fn raise_system_limit(&mut self) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        self.destination.install_system_limit()?;
        self.terminal = YieldingResumeTerminal::Raised;
        Ok(())
    }

    /// Atomically raise one generic `error:Reason` built from retained roots.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// reason plan cannot be built, or exception publication is rejected.
    pub fn raise_error(
        &mut self,
        local_roots: &[YieldingRootId],
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(local_roots.len(), build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.destination.install_error_plan(plan, local_roots)?;
        self.terminal = YieldingResumeTerminal::Raised;
        Ok(())
    }

    /// Atomically raise one exact streaming-hash private-NIF failure.
    ///
    /// A rejected destination attempt restores this context to active so the
    /// same scalar kind and retained origin roots can be retried without
    /// replaying native hash work.
    ///
    /// # Errors
    ///
    /// Returns the destination's typed prepublication rejection. The context
    /// remains active so allocation, build, and root-inventory failures can
    /// retry the same request.
    pub fn raise_crypto_hash_nif_error(
        &mut self,
        kind: CryptoHashNifErrorKind,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_crypto_hash_nif_error(kind) {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically raise `length/1`'s late improper-list `badarg` while
    /// preserving the exact original argument in its synthetic top frame.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the atomic exception publication.
    pub fn raise_length_badarg(
        &mut self,
        original: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        self.destination.install_length_badarg(original)?;
        self.terminal = YieldingResumeTerminal::Raised;
        Ok(())
    }
}

/// Typed state machine for native CPU work that must cooperate with BEAM
/// scheduling.
///
/// Under the selected resident boundary, implementations retain only scalar
/// state, host buffers, and opaque [`YieldingRootId`] values. The process-owned
/// wrapper owns every execution word and reports occupied slab slots to the
/// complete scheduler RootInventory.
/// This protocol is deliberately separate from async traps: resuming it never
/// waits for external readiness and must perform a bounded amount of CPU work.
/// It is deliberately not `Send`, because retained terms may point into the
/// process arena; the scheduler pins a task while a continuation is installed.
#[doc(hidden)]
pub trait YieldingBifContinuation: 'static {
    /// Run one bounded slice.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resume(&mut self) -> YieldingBifStep;

    /// Run one bounded selected slice under the exact resident destination.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure>;

    /// Visit every retained term slot that remains live across slices.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut dreamvm_term::Term> + '_>;

    /// Exact number of mutable slots reported by the legacy root visitor.
    ///
    /// This method is immutable and must not change continuation state. The
    /// scheduler uses it only for capacity planning, then checks it against the
    /// subsequent single mutable enumeration before collection can proceed.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn term_root_count(&self) -> usize;
}

/// One bounded slice of a mailbox message whose payload is built directly in
/// its receiving mailbox residency (the process heap or an off-heap fragment).
///
/// Unlike [`YieldingBifStep`], completion does not become a BIF return value.
/// The process signal drain converts the placeholder at its original arrival
/// position into these messages.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
pub enum DeferredMessageBuildStep {
    /// More construction remains. The placeholder stays in the inbox and the
    /// process yields before it can inspect later messages.
    Yielded { reductions: u32 },
    /// Construction finished. `messages` replaces the placeholder in order.
    Complete {
        messages: Vec<dreamvm_term::Term>,
        reductions: u32,
        /// Whether `messages` live in independent off-heap fragments.
        off_heap: bool,
    },
}

/// One allocation-complete selected deferred-message build.
///
/// The semantic plan names only roots local to the process-owned builder. The
/// scheduler maps those ordinals into the complete destination inventory
/// before any heap mutation. A successful nonterminal build replaces the
/// builder's current partial root; a terminal build produces one tuple whose
/// children are the exact mailbox messages published at the retained signal
/// position.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a deferred-message build must install or remain unchanged"]
pub struct PreparedDeferredMessageBuild {
    plan: dreamvm_term::PreparedTermBuildPlan,
    local_roots: Box<[usize]>,
    reductions: u32,
    disposition: DeferredMessageBuildDisposition,
}

/// Publication shape selected by one prepared deferred-message build.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum DeferredMessageBuildDisposition {
    /// Replace the current partial root and retain the placeholder.
    Yielded,
    /// Replace the placeholder with the children of the built tuple.
    Complete {
        /// Exact number of adjacent ordinary messages in the tuple.
        message_count: usize,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedDeferredMessageBuild {
    /// Construct one purpose-specific selected build.
    #[doc(hidden)]
    pub fn new(
        plan: dreamvm_term::PreparedTermBuildPlan,
        local_roots: Box<[usize]>,
        reductions: u32,
        disposition: DeferredMessageBuildDisposition,
    ) -> Self {
        Self {
            plan,
            local_roots,
            reductions,
            disposition,
        }
    }

    /// Consume the build into its scheduler-owned preparation parts.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        dreamvm_term::PreparedTermBuildPlan,
        Box<[usize]>,
        u32,
        DeferredMessageBuildDisposition,
    ) {
        (
            self.plan,
            self.local_roots,
            self.reductions,
            self.disposition,
        )
    }
}

/// Process-owned builder for a mailbox message that cannot be constructed in
/// one bounded scheduler turn.
///
/// Implementations retain raw input plus any partially-built terms. Every
/// retained process-heap term must be exposed as a mutable root so a collection
/// between slices can relocate it; independently-owned off-heap terms are not
/// roots. Builders are intentionally not `Send`;
/// lifecycle state pins the process to its scheduler until all builders finish.
#[doc(hidden)]
pub trait DeferredMessageBuilder: 'static {
    /// Run one bounded construction slice.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resume(&mut self) -> DeferredMessageBuildStep;

    /// Prepare one bounded selected construction slice without changing the
    /// retained source or any resident root.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_selected(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, dreamvm_term::RegionSetTermBuildRejection> {
        Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)
    }

    /// The partial-root slot replaced after a yielded selected build commits.
    ///
    /// The slot stays behind the process owner. The scheduler passes the
    /// opaque built result to the process purpose terminal rather than reading
    /// or returning this word.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_partial_root_mut(&mut self) -> Option<&mut dreamvm_term::ExecutionWord> {
        None
    }

    /// Advance scalar builder state after the prepared partial-root build has
    /// committed. No allocation or fallible work is permitted here.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn commit_selected_yield(&mut self) {}

    /// Visit every retained process-heap term.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut dreamvm_term::Term> + '_>;

    /// Visit every selected process-owned word retained across slices.
    ///
    /// The complete RootInventory is the only production consumer. Detached
    /// staging owners are not resident roots and must remain in their named
    /// move-only holder instead of entering this iterator.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn execution_word_roots_mut(
        &mut self,
    ) -> Box<dyn Iterator<Item = &mut dreamvm_term::ExecutionWord> + '_>;

    /// Exact number of slots returned by the selected root visitor.
    ///
    /// This method is immutable and must not change builder state. The
    /// scheduler uses it only for capacity planning, then checks it against the
    /// subsequent single mutable enumeration before collection can proceed.
    fn term_root_count(&self) -> usize;
}

/// The native selective-receive request payload ([`NativeOutcome::AwaitMailbox`]).
///
/// A native body returns this to park until an inbox MESSAGE whose term carries
/// one of `refs` at a fixed position arrives (or is already queued). Matching is
/// reference equality at fixed tuple positions; no user predicate runs in the
/// scheduler's inbox path. Most protocols watch one or two refs, so those cases
/// stay inline. Larger sets are supported and spill to the heap.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
pub struct MailboxAwait {
    /// The refs to watch at the fixed tuple positions. A `SmallVec` keeps up to
    /// two refs allocation-free.
    pub refs: smallvec::SmallVec<[dreamvm_term::Ref; 2]>,
    /// Relative timeout in monotonic milliseconds, or `None` for `infinity`.
    /// A deadline arms a `DeliveryKind::AwaitTimeout` wheel entry; on expiry the
    /// await resolves with the atom `timeout` in `X[0]`.
    pub deadline_ms: Option<u64>,
    /// How the runtime presents a match or timeout back to the native caller.
    pub result: MailboxAwaitResult,
    /// Routing state the runtime releases after any terminal outcome.
    pub cleanup: MailboxAwaitCleanup,
}

/// Runtime-owned cleanup attached to a native mailbox protocol.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
#[doc(hidden)]
pub enum MailboxAwaitCleanup {
    /// The await owns no monitor or alias routing state.
    None,
    /// Remove a process monitor and, when present, its reply alias.
    Monitor(Box<MailboxAwaitMonitorCleanup>),
}

/// Process-monitor routing state owned by an internal mailbox protocol.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
#[doc(hidden)]
pub struct MailboxAwaitMonitorCleanup {
    /// Optional reply alias registered for the caller.
    pub alias: Option<dreamvm_term::Ref>,
    /// Monitor reference to remove with flush semantics.
    pub monitor: dreamvm_term::Ref,
    /// Process monitored by `monitor`.
    pub target: dreamvm_term::Pid,
}

/// Why a native mailbox continuation resumed.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
#[doc(hidden)]
pub enum MailboxAwaitEvent {
    /// A watched message arrived. The term is the bare mailbox message, before
    /// any runtime result wrapper is applied.
    Message(dreamvm_term::Term),
    /// The await deadline elapsed before a watched message arrived.
    TimedOut,
    /// An observable exit interrupted an otherwise unresolved await.
    Interrupted,
}

/// A single-use continuation for an internal native mailbox protocol.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type MailboxAwaitContinuation =
    Box<dyn FnOnce(MailboxAwaitEvent) -> Result<dreamvm_term::Term, Exception> + Send + 'static>;

#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub enum MailboxAwaitResult {
    /// Return `{ok, Message}` on a match and `timeout` at the deadline.
    Raw,
    /// Unwrap a `dreamvm_native:get_state` system reply.
    GetState,
    /// Resume a single-use native continuation with the mailbox outcome before
    /// bytecode continues. This is for internal scheduler-bound specialists;
    /// application code should use a process home such as `Fiber`.
    Resume(MailboxAwaitContinuation),
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl std::fmt::Debug for MailboxAwaitResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Raw => f.write_str("Raw"),
            Self::GetState => f.write_str("GetState"),
            Self::Resume(_) => f.write_str("Resume(<continuation>)"),
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl MailboxAwait {
    /// Build a mailbox-await request watching `refs` with an optional relative
    /// `deadline_ms` timeout. Convenience for native bodies and tests.
    pub fn new(
        refs: impl IntoIterator<Item = dreamvm_term::Ref>,
        deadline_ms: Option<u64>,
    ) -> Self {
        Self {
            refs: refs.into_iter().collect(),
            deadline_ms,
            result: MailboxAwaitResult::Raw,
            cleanup: MailboxAwaitCleanup::None,
        }
    }

    /// Build the await used by `dreamvm_native:get_state`.
    pub fn get_state(
        alias: dreamvm_term::Ref,
        monitor: dreamvm_term::Ref,
        target: dreamvm_term::Pid,
        deadline_ms: Option<u64>,
    ) -> Self {
        Self {
            refs: smallvec::smallvec![alias.clone(), monitor.clone()],
            deadline_ms,
            result: MailboxAwaitResult::GetState,
            cleanup: MailboxAwaitCleanup::Monitor(Box::new(MailboxAwaitMonitorCleanup {
                alias: Some(alias),
                monitor,
                target,
            })),
        }
    }

    /// Build an internal mailbox await that resumes native code before the
    /// calling BEAM process continues.
    ///
    /// The continuation runs once on the scheduler thread. It receives the
    /// matched message, timeout, or exit interruption as an owned event and
    /// returns the term or exception that the original native call exposes to
    /// bytecode. It must not block. Use a native process home when the resumed
    /// work itself needs to suspend.
    pub fn resume<F>(
        refs: impl IntoIterator<Item = dreamvm_term::Ref>,
        deadline_ms: Option<u64>,
        continuation: F,
    ) -> Self
    where
        F: FnOnce(MailboxAwaitEvent) -> Result<dreamvm_term::Term, Exception> + Send + 'static,
    {
        Self {
            refs: refs.into_iter().collect(),
            deadline_ms,
            result: MailboxAwaitResult::Resume(Box::new(continuation)),
            cleanup: MailboxAwaitCleanup::None,
        }
    }

    /// Arrange for the runtime to remove a protocol-owned process monitor when
    /// this await completes, times out, or is interrupted.
    ///
    /// `alias` is the optional reply alias associated with the monitor. The
    /// local plain-reference `$gen_call` form passes `None`.
    pub fn with_monitor_cleanup(
        mut self,
        monitor: dreamvm_term::Ref,
        target: dreamvm_term::Pid,
        alias: Option<dreamvm_term::Ref>,
    ) -> Self {
        self.cleanup = MailboxAwaitCleanup::Monitor(Box::new(MailboxAwaitMonitorCleanup {
            alias,
            monitor,
            target,
        }));
        self
    }

    /// Apply this await's result policy to one resolution.
    ///
    /// `default` is the existing BEAM-facing result for the raw and built-in
    /// protocols. A resumed native continuation instead receives `event` and
    /// supplies the final value or exception.
    ///
    /// # Errors
    ///
    /// Returns whatever `Err(Exception)` the resumed continuation produces
    /// when this await was built via [`Self::resume`] -- the continuation,
    /// not this method, decides the exception. Returns `Ok(default)` for the
    /// `Raw` and `GetState` policies, which cannot fail here.
    pub fn finish(
        self,
        event: MailboxAwaitEvent,
        default: dreamvm_term::Term,
    ) -> Result<dreamvm_term::Term, Exception> {
        match self.result {
            MailboxAwaitResult::Resume(continuation) => continuation(event),
            MailboxAwaitResult::Raw | MailboxAwaitResult::GetState => Ok(default),
        }
    }
}

impl From<dreamvm_term::Term> for NativeOutcome {
    fn from(t: dreamvm_term::Term) -> Self {
        NativeOutcome::Return(t)
    }
}

impl std::fmt::Debug for NativeOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NativeOutcome::Return(t) => f.debug_tuple("Return").field(t).finish(),
            NativeOutcome::Except(e) => f.debug_tuple("Except").field(e).finish(),
            NativeOutcome::Trap(_) => f.write_str("Trap(<future>)"),
            NativeOutcome::Yielding(_) => f.write_str("Yielding(<continuation>)"),
            NativeOutcome::ApplyFunCall { cont, execution } => f
                .debug_struct("ApplyFunCall")
                .field("cont", cont)
                .field("execution", execution)
                .finish(),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            NativeOutcome::AwaitMailbox(spec) => f.debug_tuple("AwaitMailbox").field(spec).finish(),
        }
    }
}

/// `PartialEq` for test convenience: two `NativeOutcome::Return` values are
/// equal iff their terms are equal. `Except` compares by exception equality.
/// `Trap` is never equal to anything -- futures have no identity; equality
/// would require polling. `ApplyFunCall` compares by continuation identity.
/// `AwaitMailbox` never reports equal -- a parked request has no identity; it
/// falls into the `_ => false` catch-all.
impl PartialEq for NativeOutcome {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (NativeOutcome::Return(a), NativeOutcome::Return(b)) => a == b,
            (NativeOutcome::Except(a), NativeOutcome::Except(b)) => a == b,
            (
                NativeOutcome::ApplyFunCall {
                    cont: a,
                    execution: ae,
                },
                NativeOutcome::ApplyFunCall {
                    cont: b,
                    execution: be,
                },
            ) => a == b && ae == be,
            _ => false,
        }
    }
}

// `NativeOutcome` is deliberately NOT `Clone`. Trap futures and yielding
// continuations are live, single-owner computations; the old `BifReturn`
// carried a `Clone` impl whose `Trap` arm panicked at runtime. That landmine is
// removed by construction -- the type simply does not implement `Clone`.

impl NativeOutcome {
    /// Collapse a *synchronous* outcome back to `Result<Term, Exception>` --
    /// `Return` -> `Ok`, `Except` -> `Err`.
    ///
    /// Convenience for callers (chiefly tests and the differential oracle
    /// harness) that dispatch a known-synchronous BIF and want the classic
    /// value-or-raise shape.
    ///
    /// # Errors
    ///
    /// Returns `Err(e)` when the outcome is `Except(e)` -- the BIF raised
    /// instead of returning a value.
    ///
    /// # Panics
    ///
    /// Panics on yielding, parking, or higher-order outcomes. Those have no
    /// synchronous value, so reaching one here is a test or harness bug (the
    /// BIF under test is not synchronous).
    pub fn into_sync_result(self) -> Result<dreamvm_term::Term, Exception> {
        match self {
            NativeOutcome::Return(t) => Ok(t),
            NativeOutcome::Except(e) => Err(e),
            NativeOutcome::Trap(_) => {
                panic!("NativeOutcome::into_sync_result called on a Trap (async) outcome")
            }
            NativeOutcome::Yielding(_) => {
                panic!("NativeOutcome::into_sync_result called on a Yielding (CPU) outcome")
            }
            NativeOutcome::ApplyFunCall { .. } => {
                panic!("NativeOutcome::into_sync_result called on an ApplyFunCall (HO) outcome")
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            NativeOutcome::AwaitMailbox(_) => {
                panic!(
                    "NativeOutcome::into_sync_result called on an AwaitMailbox (parking) outcome"
                )
            }
        }
    }
}

/// Signature for a hand-written or macro-emitted BIF dispatch entry.
///
/// Every BIF crate's dispatch table holds entries of this type. Changing
/// this signature updates one place.
///
/// Returns [`NativeOutcome`] directly: the outcome protocol folds the
/// synchronous-raise path into `NativeOutcome::Except`, so there is no outer
/// `Result`. The macro shim performs that fold at the boundary (an inner-body
/// `Err(exc)` becomes `NativeOutcome::Except(exc)`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type BifFn = fn(args: &[dreamvm_term::Term]) -> NativeOutcome;

/// A size-proportional reduction-cost function for a BIF.
///
/// Generated by the `#[bif]` macro only when the `cost = "..."` attribute is
/// a *dynamic* DSL expression (one that references `len(argN)`), e.g.
/// `cost = "len(arg1) / 16"` for `erlang:length/1`. It receives the live
/// argument slice and returns the unscaled reduction cost; the dispatch path
/// scales it by the policy multiplier exactly as it does a static cost model.
///
/// Static costs use [`BifCostModel::Constant`]. Registry-backed dispatch paths
/// evaluate either model before argument decoding and apply the active
/// scheduler policy's multiplier.
pub type BifCostFn = fn(args: &[dreamvm_term::Term]) -> u32;

/// Maximum list cells a dynamic BIF cost callback examines synchronously.
///
/// The largest list divisor in the production cost descriptors is 40 cells
/// per reduction. Scanning one ordinary 4,000-reduction slot therefore
/// preserves enough information to exhaust the caller's current slot without
/// allowing cost evaluation itself to become an unbounded scheduler task.
#[doc(hidden)]
pub const BIF_COST_LIST_CELL_LIMIT: u32 = 160_000;

/// Return the bounded structural length used by dynamic BIF cost callbacks.
///
/// Binary, tuple, and map lengths are stored by their representations and
/// remain exact. Lists have no cached length, so their cons spine is examined
/// only up to [`BIF_COST_LIST_CELL_LIMIT`]. Other term shapes retain the
/// dynamic cost DSL's non-zero fallback.
#[doc(hidden)]
pub fn bif_cost_term_len(term: &dreamvm_term::Term) -> u32 {
    use dreamvm_term::ReprView;

    match term.view() {
        ReprView::Binary(bytes) => bytes.len().min(u32::MAX as usize) as u32,
        ReprView::Tuple(elements) => elements.len().min(u32::MAX as usize) as u32,
        ReprView::Map(map) => map.len().min(u32::MAX as usize) as u32,
        ReprView::HamtMap(map) => map.len().min(u32::MAX as usize) as u32,
        ReprView::Cons(_, _) => bounded_list_cell_count(term, BIF_COST_LIST_CELL_LIMIT),
        _ => 1,
    }
}

fn bounded_list_cell_count(term: &dreamvm_term::Term, limit: u32) -> u32 {
    let mut count = 0;
    let mut current = term;
    while count < limit {
        let dreamvm_term::ReprView::Cons(_, tail) = current.view() else {
            break;
        };
        count += 1;
        current = tail;
    }
    count
}

/// Executable reduction-cost model attached to a BIF registration.
///
/// These are the two cost shapes DREAM executes today. A constant covers
/// literal, const-path, and macro-defaulted declarations. A native callback
/// preserves the existing source-authored dynamic DSL exactly, including its
/// expression for cold inspection. Runtime tables evaluate the model directly;
/// provenance and charge ownership remain separate metadata axes.
#[derive(Clone, Copy)]
pub enum BifCostModel {
    /// A flat reduction charge.
    Constant(u32),
    /// A source-authored argument-dependent cost callback.
    NativeCallback {
        /// Callback evaluated against the live BEAM arguments.
        callback: BifCostFn,
        /// Authored dynamic DSL expression, excluding the surrounding quotes.
        expression: &'static str,
    },
}

impl BifCostModel {
    /// Evaluate this model against the live BEAM arguments.
    #[inline]
    pub fn evaluate(self, args: &[dreamvm_term::Term]) -> u32 {
        match self {
            Self::Constant(cost) => cost,
            Self::NativeCallback { callback, .. } => callback(args),
        }
    }

    /// Return the flat value when this is a constant model.
    pub const fn constant(self) -> Option<u32> {
        match self {
            Self::Constant(cost) => Some(cost),
            Self::NativeCallback { .. } => None,
        }
    }

    /// Return the source expression when this is a native callback model.
    pub const fn expression(self) -> Option<&'static str> {
        match self {
            Self::Constant(_) => None,
            Self::NativeCallback { expression, .. } => Some(expression),
        }
    }
}

impl std::fmt::Debug for BifCostModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Constant(cost) => f.debug_tuple("Constant").field(cost).finish(),
            Self::NativeCallback { expression, .. } => f
                .debug_struct("NativeCallback")
                .field("expression", expression)
                .finish_non_exhaustive(),
        }
    }
}

#[cfg(test)]
mod bif_cost_term_len_tests {
    use super::{bif_cost_term_len, bounded_list_cell_count};
    use dreamvm_term::Term;

    fn list_with_improper_tail(cells: usize, tail: Term) -> Term {
        (0..cells).rev().fold(tail, |tail, value| {
            Term::cons(Term::from(value as u32), tail)
        })
    }

    #[test]
    fn list_cost_length_counts_proper_and_improper_cons_cells() {
        let proper = list_with_improper_tail(3, Term::nil());
        let improper = list_with_improper_tail(3, Term::from(99));

        assert_eq!(bif_cost_term_len(&proper), 3);
        assert_eq!(bif_cost_term_len(&improper), 3);
    }

    #[test]
    fn list_cost_length_stops_at_the_scan_limit() {
        let list = list_with_improper_tail(4, Term::nil());

        assert_eq!(bounded_list_cell_count(&list, 2), 2);
    }

    #[test]
    fn cost_length_keeps_constant_time_shapes_exact() {
        assert_eq!(bif_cost_term_len(&Term::binary(vec![0; 7])), 7);
        assert_eq!(bif_cost_term_len(&Term::tuple(vec![Term::nil(); 5])), 5);
        assert_eq!(bif_cost_term_len(&Term::from(42)), 1);
    }
}

/// Signature for a user-registered Rust "double" callable from BEAM through
/// `dreamvm_test:rust(Name, Args)`. The double receives the call's argument
/// terms and returns a term or raises an [`Exception`]. Raw terms in / out: the
/// registration stays free of the SDK codec so the low-level `dreamvm_test:rust`
/// dispatch (in `dreamvm-bif-erlang`) can iterate and call it; a codec-typed
/// ergonomic wrapper is a separate layer above this.
pub type RustDoubleFn = fn(args: &[dreamvm_term::Term]) -> Result<dreamvm_term::Term, Exception>;

/// One user-registered Rust double: a name BEAM code addresses it by, plus the
/// erased term-in/term-out callback. Collected via `inventory` exactly like
/// the native registries, so a double registered in any linked crate is
/// reachable from `dreamvm_test:rust/2`. That verb is capability-gated on `doubles`, so
/// the doubles are callable only on a VM constructed with the capability --
/// absent on a production VM.
pub struct RustDoubleRegistration {
    /// The name BEAM addresses this double by in `dreamvm_test:rust(Name, Args)`.
    pub name: &'static str,
    /// The erased term-in/term-out callback.
    pub call: RustDoubleFn,
}

inventory::collect!(RustDoubleRegistration);

/// Re-exported so [`register_rust_double!`] can submit through `$crate::inventory`
/// from any consumer crate without a direct `inventory` dependency.
pub use inventory;

/// Register a Rust double under `name` for `dreamvm_test:rust(name, args)`.
/// `call` is a `fn(&[Term]) -> Result<Term, Exception>`. Link-time registration
/// (`inventory`), like `register_live_view!`; the double is callable only on a
/// VM with the `doubles` test capability.
///
/// ```ignore
/// fn adder(args: &[dreamvm_term::Term]) -> Result<dreamvm_term::Term, dreamvm_error::Exception> {
///     // ... sum the argument terms ...
/// }
/// dreamvm_error::register_rust_double!("adder", adder);
/// ```
#[macro_export]
macro_rules! register_rust_double {
    ($name:expr, $call:expr) => {
        $crate::inventory::submit! {
            $crate::RustDoubleRegistration {
                name: $name,
                call: $call,
            }
        }
    };
}

/// The identity and declaring crate of one `#[bif]` function.
///
/// `#[bif]` emits a public, doc-hidden `*_BIF` constant of this type and
/// submits the same value to a link-time inventory. Most applications never
/// use the type directly. Native crates pass the generated constants to
/// `register_nif_interception!`, which can then verify that an unchanged NIF
/// wrapper has exactly the native functions its declaration names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BifDeclaration {
    /// The BEAM module name.
    pub module: &'static str,
    /// The BEAM function name.
    pub function: &'static str,
    /// The BEAM arity.
    pub arity: u32,
    /// The Cargo package that contains the `#[bif]` declaration.
    pub native_impl: &'static str,
}

impl std::fmt::Display for BifDeclaration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}/{}", self.module, self.function, self.arity)
    }
}

inventory::collect!(BifDeclaration);

/// Where a stateless BIF registration may be resolved by BEAM code.
///
/// Most BIFs are [`Public`](Self::Public): external calls, dynamic MFA lookup,
/// and a loaded module's local NIF stub may all resolve them. A
/// [`PrivateNif`](Self::PrivateNif) row exists only to replace the `nif_start`
/// stub of the same loaded module. It remains absent from external MFA lookup,
/// builtin enumeration, and public-surface tooling, matching OTP NIF helpers
/// that are named in `-nifs` but not exported.
#[cfg_attr(
    feature = "term-heap-kernel-migration",
    doc = r#"

The selected feature does not expose the legacy stateless registration pole:

```compile_fail
use dreamvm_error::{BifFn, BifRegistration};

fn legacy_registration_is_absent() {
    let _manual = BifRegistration::manual;
    let _inventory = dreamvm_error::inventory::iter::<BifRegistration>;
    let _callback: Option<BifFn> = None;
}
```
"#
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BifVisibility {
    /// Ordinary BIF, resolvable through public and local native dispatch.
    Public,
    /// Native body reachable only from its containing module's NIF stub.
    PrivateNif,
}

/// A BIF registration submitted to the link-time inventory by `#[bif]`.
///
/// The runtime collects these records into its dispatch table at startup.
/// Process-aware BIFs use their separate environment inventory.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Clone, Copy)]
pub struct BifRegistration {
    /// The Erlang module name, e.g. `"erlang"`.
    pub module: &'static str,
    /// The Erlang function name, e.g. `"+"`.
    pub function: &'static str,
    /// The Erlang arity.
    pub arity: u32,
    /// Executable reduction-cost model charged to the calling process.
    pub cost_model: BifCostModel,
    /// The BIF body function pointer (via per-arity shim generated by `#[bif]`).
    pub func: BifFn,
    /// Cold authoring metadata for reduction-cost tooling.
    ///
    /// Runtime accounting uses [`cost_model`](Self::cost_model) only. This
    /// record preserves where that cost came from, which component owns the
    /// charge, and the scheduling class so audit tools do not have to infer
    /// them from BIF bodies.
    pub cost_metadata: BifCostMetadata,
    /// Optional capability tag. `None` (the default for every BIF) means the
    /// registration is unconditional and enters every VM's table. `Some(tag)`
    /// means the BIF enters a VM's table only when `tag` is in the VM's
    /// construction-time capability set (`BifTable::with_capabilities`); on a
    /// VM without it the BIF is structurally absent -- invisible to
    /// `function_exported/3`, `call_ext` lowering, and dynamic dispatch. This
    /// is how the `dreamvm_test` veneer stays absent on a production VM.
    pub capability: Option<&'static str>,
    /// Whether ordinary external MFA lookup may resolve this registration.
    pub visibility: BifVisibility,
    /// Cargo package that emitted this registration.
    pub native_impl: &'static str,
    /// Rust module path at the declaration site.
    pub origin: &'static str,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl BifRegistration {
    /// Construct a complete descriptor for a hand-written registration.
    ///
    /// Manual callers must state the constant cost, cost metadata, and both
    /// provenance fields. This constructor deliberately creates a constant
    /// model with no capability gate; macro-authored declarations use their
    /// generated inventory descriptor instead.
    #[allow(clippy::too_many_arguments)]
    pub const fn manual(
        module: &'static str,
        function: &'static str,
        arity: u32,
        cost: u32,
        func: BifFn,
        cost_metadata: BifCostMetadata,
        native_impl: &'static str,
        origin: &'static str,
    ) -> Self {
        Self {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(cost),
            func,
            cost_metadata,
            capability: None,
            visibility: BifVisibility::Public,
            native_impl,
            origin,
        }
    }

    /// Restrict this registration to its loaded module's local NIF stub.
    ///
    /// The dense dispatch row remains present, but ordinary MFA lookup cannot
    /// resolve it. This is a construction helper for the rare manual private
    /// registration; `#[bif(visibility = "private_nif")]` is the canonical
    /// declaration form.
    pub const fn private_nif(mut self) -> Self {
        self.visibility = BifVisibility::PrivateNif;
        self
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
inventory::collect!(BifRegistration);

/// Declaration-time provenance of a BIF's executable cost model, recorded by
/// `#[bif]`.
///
/// The macro sets [`Explicit`](Self::Explicit) when the author wrote
/// `cost = ...` at the site and [`Default`](Self::Default) when it fell back to
/// the macro's constant. A cost-calibration overlay uses this to decide whether
/// a measured value may replace the registered one: only `Default` entries are
/// eligible; an `Explicit` cost is authoritative (it is where the OTP-parity
/// trap bounds live) and is never overridden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeclaredBifCostProvenance {
    /// The author pinned the cost with `cost = ...` at the `#[bif]` site.
    Explicit,
    /// The macro supplied its fallback constant; no `cost =` at the site.
    Default,
}

/// Registration pole used by the construction-time BIF-cost overlay.
///
/// Process- and environment-aware BIFs share one runtime index but remain
/// distinct declaration surfaces. Keeping the pole in the overlay key prevents
/// an otherwise identical MFA from crossing that boundary accidentally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BifCostPole {
    /// Stateless BIF dispatch.
    Stateless,
    /// `#[bif(wants_process = true)]` dispatch.
    Process,
    /// `#[bif(wants_env = true)]` dispatch.
    Env,
}

/// One reviewed, executable-embedded replacement for a macro-defaulted cost.
///
/// Matching is exact across the pole, MFA, declaring package, and Rust origin.
/// The extra identity prevents a calibration for one implementation from
/// silently applying after that MFA moves to a different native body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EmbeddedBifCost {
    /// Registration pole.
    pub pole: BifCostPole,
    /// BEAM module name.
    pub module: &'static str,
    /// BEAM function name.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u32,
    /// Cargo package that owns the native declaration.
    pub native_impl: &'static str,
    /// Rust module path at the declaration site.
    pub origin: &'static str,
    /// Reviewed constant replacement.
    pub cost: u32,
}

/// Immutable construction-time cost overlay embedded in the executable.
///
/// DREAM does not read a calibration file or consult this slice while a BIF is
/// running. Each runtime table resolves its registrations once while it is
/// built and stores the resulting executable model in its dispatch slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedBifCostOverlay {
    entries: &'static [EmbeddedBifCost],
}

impl EmbeddedBifCostOverlay {
    /// An overlay with no reviewed replacements.
    pub const EMPTY: Self = Self { entries: &[] };

    /// Build an overlay over executable-embedded rows.
    pub const fn new(entries: &'static [EmbeddedBifCost]) -> Self {
        Self { entries }
    }

    /// Return the embedded rows for cold inspection.
    pub const fn entries(self) -> &'static [EmbeddedBifCost] {
        self.entries
    }

    /// Reject duplicate exact keys before any table is built.
    ///
    /// An overlay is reviewed framework configuration, so ambiguity is an
    /// invariant violation rather than a user-input error. Validation is
    /// construction-only and deliberately absent from dispatch.
    ///
    /// # Panics
    ///
    /// Panics if two rows share the exact pole, MFA, native package, and Rust
    /// origin.
    pub fn validate(self) {
        for (index, row) in self.entries.iter().enumerate() {
            for duplicate in &self.entries[index + 1..] {
                if row.pole == duplicate.pole
                    && row.module == duplicate.module
                    && row.function == duplicate.function
                    && row.arity == duplicate.arity
                    && row.native_impl == duplicate.native_impl
                    && row.origin == duplicate.origin
                {
                    panic!(
                        "duplicate embedded BIF cost for {:?} {}:{}/{} (`{}` at `{}`)",
                        row.pole, row.module, row.function, row.arity, row.native_impl, row.origin,
                    );
                }
            }
        }
    }

    /// Resolve one registration according to the overlay precedence contract.
    ///
    /// Explicit source costs always win. An overlay row can replace only a
    /// normal, descriptor-owned, macro-defaulted DREAM `#[bif]`; all other
    /// defaults retain their source model. Matching is exact on every identity
    /// field and happens only while the runtime table is constructed.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve(
        self,
        pole: BifCostPole,
        module: &'static str,
        function: &'static str,
        arity: u32,
        native_impl: &'static str,
        origin: &'static str,
        source_model: BifCostModel,
        metadata: BifCostMetadata,
    ) -> ResolvedBifCost {
        if metadata.declared_provenance == DeclaredBifCostProvenance::Explicit {
            return ResolvedBifCost {
                model: source_model,
                provenance: ResolvedBifCostProvenance::SourceExplicit,
            };
        }

        let eligible = metadata.authoring_surface == NativeAuthoringSurface::DreamBif
            && metadata.schedule == BifSchedule::Normal
            && metadata.charge_owner == ReductionChargeOwner::DispatchDescriptor;
        if eligible
            && let Some(row) = self.entries.iter().find(|row| {
                row.pole == pole
                    && row.module == module
                    && row.function == function
                    && row.arity == arity
                    && row.native_impl == native_impl
                    && row.origin == origin
            })
        {
            return ResolvedBifCost {
                model: BifCostModel::Constant(row.cost),
                provenance: ResolvedBifCostProvenance::EmbeddedOverlay,
            };
        }

        ResolvedBifCost {
            model: source_model,
            provenance: ResolvedBifCostProvenance::SourceDefault,
        }
    }
}

impl Default for EmbeddedBifCostOverlay {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Provenance of the executable cost stored in a completed runtime table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolvedBifCostProvenance {
    /// An explicit source declaration remained authoritative.
    SourceExplicit,
    /// An exact reviewed embedded row replaced an eligible source default.
    EmbeddedOverlay,
    /// The macro-provided source default remained in effect.
    SourceDefault,
}

/// Executable cost and its resolution result after table construction.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedBifCost {
    /// Executable model stored in the completed table.
    pub model: BifCostModel,
    /// Why this model won.
    pub provenance: ResolvedBifCostProvenance,
}

/// Component responsible for charging a BIF's non-baseline work.
///
/// This classification is descriptive metadata. Runtime accounting does not
/// branch on it; it lets cost audits avoid double-counting work already charged
/// by a BIF body, a resumable continuation, or a runtime intercept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReductionChargeOwner {
    /// The dispatch descriptor's cost model owns the whole charge.
    DispatchDescriptor,
    /// The descriptor owns the baseline and the body reports additional work.
    DispatchDescriptorAndBody,
    /// The descriptor owns the baseline and a continuation reports slices.
    DispatchDescriptorAndContinuation,
    /// A context-owning runtime intercept performs the live accounting.
    RuntimeIntercept,
}

/// Scheduling class declared for a BIF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BifSchedule {
    /// Runs on an ordinary scheduler thread.
    Normal,
    /// Runs through the dirty-CPU offload contract.
    DirtyCpu,
    /// Runs through the dirty-I/O offload contract.
    DirtyIo,
}

/// Source authoring surface that produced a native registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeAuthoringSurface {
    /// DREAM's canonical `#[bif]` surface.
    DreamBif,
    /// The Rustler compatibility `#[nif]` lowering surface.
    ///
    /// Generated Rustler shim code owns this classification. Hand-written
    /// DREAM-native registrations must use [`Self::DreamBif`] through the
    /// ordinary `#[bif]` macro rather than claim Rustler provenance.
    Rustler,
    /// A hand-written registration predating complete declaration metadata.
    LegacyManual,
}

/// Shape of the cost expression written at the declaration site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeclaredBifCostKind {
    /// No cost was written; the macro supplied its fallback.
    Default,
    /// An integer literal was written.
    Literal,
    /// A Rust `u32` const path was written.
    ConstPath,
    /// A quoted argument-dependent cost DSL expression was written.
    DynamicDsl,
    /// A hand-written row has no complete authoring record.
    LegacyIncomplete,
}

/// Cold reduction-cost metadata attached to every BIF registration.
///
/// There is deliberately no [`Default`] implementation: every construction
/// site must state or intentionally select the provenance, charge owner, and
/// scheduling class. The const constructors keep generated and static
/// registries concise without making any combination implicit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BifCostMetadata {
    /// Whether the registered descriptor cost was authored or macro-defaulted.
    pub declared_provenance: DeclaredBifCostProvenance,
    /// Component responsible for charging non-baseline work.
    pub charge_owner: ReductionChargeOwner,
    /// Scheduling class declared for the BIF.
    pub schedule: BifSchedule,
    /// Surface through which the declaration was authored.
    pub authoring_surface: NativeAuthoringSurface,
    /// Source shape of the declared cost.
    pub declared_cost_kind: DeclaredBifCostKind,
    /// Authored non-callback cost spelling.
    ///
    /// Dynamic callback expressions live once in
    /// [`BifCostModel::NativeCallback`], rather than being duplicated here.
    pub declared_cost: Option<&'static str>,
}

impl BifCostMetadata {
    /// Construct metadata for a hand-written registration.
    ///
    /// The three historical fields are retained, while source spelling and
    /// authoring-surface evidence are conservatively marked incomplete.
    pub const fn new(
        declared_provenance: DeclaredBifCostProvenance,
        charge_owner: ReductionChargeOwner,
        schedule: BifSchedule,
    ) -> Self {
        Self {
            declared_provenance,
            charge_owner,
            schedule,
            authoring_surface: NativeAuthoringSurface::LegacyManual,
            declared_cost_kind: DeclaredBifCostKind::LegacyIncomplete,
            declared_cost: None,
        }
    }

    /// Construct the complete metadata emitted by a declaration macro.
    pub const fn declared(
        declared_provenance: DeclaredBifCostProvenance,
        charge_owner: ReductionChargeOwner,
        schedule: BifSchedule,
        authoring_surface: NativeAuthoringSurface,
        declared_cost_kind: DeclaredBifCostKind,
        declared_cost: Option<&'static str>,
    ) -> Self {
        Self {
            declared_provenance,
            charge_owner,
            schedule,
            authoring_surface,
            declared_cost_kind,
            declared_cost,
        }
    }

    /// Construct metadata for an explicitly authored descriptor cost.
    pub const fn explicit(charge_owner: ReductionChargeOwner, schedule: BifSchedule) -> Self {
        Self::new(DeclaredBifCostProvenance::Explicit, charge_owner, schedule)
    }

    /// Construct metadata for a macro-defaulted descriptor cost.
    pub const fn defaulted(charge_owner: ReductionChargeOwner, schedule: BifSchedule) -> Self {
        Self::new(DeclaredBifCostProvenance::Default, charge_owner, schedule)
    }

    /// Conservative metadata for hand-written registrations whose original
    /// cost spelling is unavailable.
    pub const fn legacy() -> Self {
        Self::explicit(
            ReductionChargeOwner::DispatchDescriptor,
            BifSchedule::Normal,
        )
    }
}

/// Post-hoc, body-computed reduction charge for whole-term-walk BIFs.
///
/// Some BIFs charge reductions proportional to the *deep* size of a term --
/// the total node count a single traversal visits (`phash2/1,2` ->
/// `make_hash2`; `binary_to_term/1,2` -> the decode walk). The static
/// native-callback path ([`BifCostFn`]) cannot size these: a top-level
/// `len(argN)` measures only the outermost shape, and computing the deep size
/// *before* dispatch would walk the whole term a second time -- doubling the
/// work the BIF body already does.
///
/// Instead, the BIF body -- which already walks every node -- reports the work
/// it did via [`extra_reductions::charge_extra_reductions`], and the
/// execution-engine dispatch drains it with
/// [`extra_reductions::take_extra_reductions`] after the body returns, charging
/// it on top of the BIF's flat base cost. The count is the BIF's own traversal
/// count (one increment per node visited), so there is no second walk.
///
/// This mirrors OTP's `BUMP_REDS(p, (initial_reds - reds) / PER_RED)` pattern,
/// where `initial_reds - reds` is the work the BIF actually performed during
/// its single pass (`erts/emulator/beam/external.c`, `utils.c` make_hash2).
///
/// Thread-local because a scheduler thread runs at most one BIF body at a time
/// and the value is set + drained within that single synchronous dispatch
/// (no yield can interleave between the body returning and the drain). It is
/// reset by the drain, so a body that does not set it leaves the next BIF's
/// drain at zero.
pub mod extra_reductions {
    use core::cell::Cell;

    thread_local! {
        static EXTRA_BIF_REDUCTIONS: Cell<u32> = const { Cell::new(0) };
    }

    /// Record additional reductions the current BIF body performed, to be
    /// charged by the dispatch path after the body returns. Saturating-adds to
    /// any value already pending (a body that calls this more than once
    /// accumulates). Called from BIF bodies that walk a whole term.
    #[inline]
    pub fn charge_extra_reductions(reds: u32) {
        EXTRA_BIF_REDUCTIONS.with(|c| c.set(c.get().saturating_add(reds)));
    }

    /// Drain and reset the pending post-hoc reduction charge. Called by the
    /// accounted execution-engine dispatch immediately after a BIF body
    /// returns. Returns 0 when the body recorded nothing (the overwhelming
    /// common case).
    #[inline]
    pub fn take_extra_reductions() -> u32 {
        EXTRA_BIF_REDUCTIONS.with(|c| c.replace(0))
    }
}

/// Default maximum stack-trace depth.
///
/// Matches OTP's `DEFAULT_BACKTRACE_SIZE` (`erts/emulator/beam/error.h:207`).
///
/// OTP source: `erts/emulator/beam/error.h`, line 207:
/// `#define DEFAULT_BACKTRACE_SIZE 8`
pub const DEFAULT_BACKTRACE_SIZE: usize = 8;

#[cfg(test)]
mod extra_reduction_tests {
    use super::{
        BifCostMetadata, BifCostModel, BifCostPole, BifSchedule, DeclaredBifCostKind,
        DeclaredBifCostProvenance, EmbeddedBifCost, EmbeddedBifCostOverlay, NativeAuthoringSurface,
        ReductionChargeOwner, ResolvedBifCostProvenance,
        extra_reductions::{charge_extra_reductions, take_extra_reductions},
    };
    use dreamvm_term::Term;

    fn arity_cost(args: &[Term]) -> u32 {
        args.len() as u32
    }

    #[test]
    fn cost_models_preserve_constant_and_callback_shapes() {
        let constant = BifCostModel::Constant(7);
        assert_eq!(constant.evaluate(&[]), 7);
        assert_eq!(constant.constant(), Some(7));
        assert_eq!(constant.expression(), None);

        let callback = BifCostModel::NativeCallback {
            callback: arity_cost,
            expression: "arity",
        };
        assert_eq!(callback.evaluate(&[Term::nil(), Term::nil()]), 2);
        assert_eq!(callback.constant(), None);
        assert_eq!(callback.expression(), Some("arity"));
    }

    const DEFAULT_METADATA: BifCostMetadata = BifCostMetadata::declared(
        DeclaredBifCostProvenance::Default,
        ReductionChargeOwner::DispatchDescriptor,
        BifSchedule::Normal,
        NativeAuthoringSurface::DreamBif,
        DeclaredBifCostKind::Default,
        None,
    );

    const ROW: EmbeddedBifCost = EmbeddedBifCost {
        pole: BifCostPole::Stateless,
        module: "demo",
        function: "run",
        arity: 1,
        native_impl: "demo-native",
        origin: "demo::run",
        cost: 41,
    };

    fn resolve(
        overlay: EmbeddedBifCostOverlay,
        pole: BifCostPole,
        metadata: BifCostMetadata,
    ) -> super::ResolvedBifCost {
        overlay.resolve(
            pole,
            ROW.module,
            ROW.function,
            ROW.arity,
            ROW.native_impl,
            ROW.origin,
            BifCostModel::Constant(1),
            metadata,
        )
    }

    #[test]
    fn exact_embedded_row_replaces_only_an_eligible_source_default() {
        static ROWS: [EmbeddedBifCost; 1] = [ROW];
        let resolved = resolve(
            EmbeddedBifCostOverlay::new(&ROWS),
            BifCostPole::Stateless,
            DEFAULT_METADATA,
        );
        assert_eq!(resolved.model.constant(), Some(41));
        assert_eq!(
            resolved.provenance,
            ResolvedBifCostProvenance::EmbeddedOverlay
        );

        let explicit = BifCostMetadata::declared(
            DeclaredBifCostProvenance::Explicit,
            ReductionChargeOwner::DispatchDescriptor,
            BifSchedule::Normal,
            NativeAuthoringSurface::DreamBif,
            DeclaredBifCostKind::Literal,
            Some("1"),
        );
        let resolved = resolve(
            EmbeddedBifCostOverlay::new(&ROWS),
            BifCostPole::Stateless,
            explicit,
        );
        assert_eq!(resolved.model.constant(), Some(1));
        assert_eq!(
            resolved.provenance,
            ResolvedBifCostProvenance::SourceExplicit
        );
    }

    #[test]
    fn overlay_matching_is_pole_and_full_native_identity_exact() {
        static WRONG_IDENTITY: [EmbeddedBifCost; 6] = [
            EmbeddedBifCost {
                pole: BifCostPole::Process,
                ..ROW
            },
            EmbeddedBifCost {
                module: "other",
                ..ROW
            },
            EmbeddedBifCost {
                function: "other",
                ..ROW
            },
            EmbeddedBifCost { arity: 2, ..ROW },
            EmbeddedBifCost {
                native_impl: "other-native",
                ..ROW
            },
            EmbeddedBifCost {
                origin: "demo::moved",
                ..ROW
            },
        ];
        let resolved = resolve(
            EmbeddedBifCostOverlay::new(&WRONG_IDENTITY),
            BifCostPole::Stateless,
            DEFAULT_METADATA,
        );
        assert_eq!(resolved.model.constant(), Some(1));
        assert_eq!(
            resolved.provenance,
            ResolvedBifCostProvenance::SourceDefault
        );
    }

    #[test]
    fn dirty_split_continuation_intercept_rustler_and_legacy_defaults_are_ineligible() {
        static ROWS: [EmbeddedBifCost; 1] = [ROW];
        let overlay = EmbeddedBifCostOverlay::new(&ROWS);
        let variants = [
            BifCostMetadata {
                schedule: BifSchedule::DirtyCpu,
                ..DEFAULT_METADATA
            },
            BifCostMetadata {
                schedule: BifSchedule::DirtyIo,
                ..DEFAULT_METADATA
            },
            BifCostMetadata {
                charge_owner: ReductionChargeOwner::DispatchDescriptorAndBody,
                ..DEFAULT_METADATA
            },
            BifCostMetadata {
                charge_owner: ReductionChargeOwner::DispatchDescriptorAndContinuation,
                ..DEFAULT_METADATA
            },
            BifCostMetadata {
                charge_owner: ReductionChargeOwner::RuntimeIntercept,
                ..DEFAULT_METADATA
            },
            BifCostMetadata {
                authoring_surface: NativeAuthoringSurface::Rustler,
                ..DEFAULT_METADATA
            },
            BifCostMetadata {
                authoring_surface: NativeAuthoringSurface::LegacyManual,
                ..DEFAULT_METADATA
            },
        ];
        for metadata in variants {
            let resolved = resolve(overlay, BifCostPole::Stateless, metadata);
            assert_eq!(resolved.model.constant(), Some(1));
            assert_eq!(
                resolved.provenance,
                ResolvedBifCostProvenance::SourceDefault
            );
        }
    }

    #[test]
    #[should_panic(expected = "duplicate embedded BIF cost")]
    fn duplicate_exact_overlay_keys_fail_at_construction() {
        static ROWS: [EmbeddedBifCost; 2] = [ROW, ROW];
        EmbeddedBifCostOverlay::new(&ROWS).validate();
    }

    #[test]
    fn charges_accumulate_and_drain_once() {
        let _ = take_extra_reductions();
        charge_extra_reductions(2);
        charge_extra_reductions(3);

        assert_eq!(take_extra_reductions(), 5);
        assert_eq!(take_extra_reductions(), 0);
    }

    #[test]
    fn accumulated_charge_saturates() {
        let _ = take_extra_reductions();
        charge_extra_reductions(u32::MAX);
        charge_extra_reductions(1);

        assert_eq!(take_extra_reductions(), u32::MAX);
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_yielding_resume_tests {
    use core::num::NonZeroU64;

    use super::*;

    fn root(wrapper: u64, slot: usize, generation: u64) -> YieldingRootId {
        YieldingRootId::from_resident_parts(
            NonZeroU64::new(wrapper).unwrap(),
            slot,
            NonZeroU64::new(generation).unwrap(),
        )
    }

    struct ProjectionDestination {
        valid: YieldingRootId,
        length_badarg: Option<YieldingRootId>,
        reject_length_badarg: bool,
        window_behavior: WindowBehavior,
        installed_target: Option<YieldingRootId>,
        install_attempts: usize,
        reject_install: bool,
    }

    #[derive(Clone, Copy)]
    enum WindowBehavior {
        Available,
        Unavailable,
        TrueWithoutVisit,
        FalseAfterVisit,
        ErrorAfterVisit,
        Repeated,
    }

    impl ProjectionDestination {
        fn validate(&self, candidate: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            (candidate == self.valid)
                .then_some(())
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }
    }

    impl YieldingResumeDestination for ProjectionDestination {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            unreachable!()
        }

        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn release_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn roots_equal(
            &mut self,
            _left: YieldingRootId,
            _right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            unreachable!()
        }

        fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            unreachable!()
        }

        fn binary_len(
            &mut self,
            candidate: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            self.validate(candidate)?;
            Ok(Some(4))
        }

        fn copy_binary_window(
            &mut self,
            candidate: YieldingRootId,
            start: usize,
            destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            self.validate(candidate)?;
            let bytes = [10_u8, 20, 30, 40];
            let Some(end) = start.checked_add(destination.len()) else {
                return Ok(false);
            };
            let Some(source) = bytes.get(start..end) else {
                return Ok(false);
            };
            destination.copy_from_slice(source);
            Ok(true)
        }

        fn visit_binary_window(
            &mut self,
            candidate: YieldingRootId,
            start: usize,
            len: usize,
            visitor: &mut dyn YieldingBinaryWindowVisitor,
        ) -> Result<bool, YieldingResumeFailure> {
            self.validate(candidate)?;
            let bytes = [10_u8, 20, 30, 40];
            let Some(end) = start.checked_add(len) else {
                return Ok(false);
            };
            let Some(source) = bytes.get(start..end) else {
                return Ok(false);
            };
            match self.window_behavior {
                WindowBehavior::Available => {
                    visitor.visit(source);
                    Ok(true)
                }
                WindowBehavior::Unavailable => Ok(false),
                WindowBehavior::TrueWithoutVisit => Ok(true),
                WindowBehavior::FalseAfterVisit => {
                    visitor.visit(source);
                    Ok(false)
                }
                WindowBehavior::ErrorAfterVisit => {
                    visitor.visit(source);
                    Err(YieldingResumeFailure::Projection)
                }
                WindowBehavior::Repeated => {
                    visitor.visit(source);
                    visitor.visit(source);
                    Ok(true)
                }
            }
        }

        fn visit_binary_window_pair(
            &mut self,
            left: YieldingRootId,
            left_start: usize,
            right: YieldingRootId,
            right_start: usize,
            len: usize,
            visitor: &mut dyn YieldingBinaryWindowPairVisitor,
        ) -> Result<bool, YieldingResumeFailure> {
            self.validate(left)?;
            self.validate(right)?;
            let bytes = [10_u8, 20, 30, 40];
            let Some(left_end) = left_start.checked_add(len) else {
                return Ok(false);
            };
            let Some(right_end) = right_start.checked_add(len) else {
                return Ok(false);
            };
            let Some(left) = bytes.get(left_start..left_end) else {
                return Ok(false);
            };
            let Some(right) = bytes.get(right_start..right_end) else {
                return Ok(false);
            };
            match self.window_behavior {
                WindowBehavior::Available => {
                    visitor.visit(left, right);
                    Ok(true)
                }
                WindowBehavior::Unavailable => Ok(false),
                WindowBehavior::TrueWithoutVisit => Ok(true),
                WindowBehavior::FalseAfterVisit => {
                    visitor.visit(left, right);
                    Ok(false)
                }
                WindowBehavior::ErrorAfterVisit => {
                    visitor.visit(left, right);
                    Err(YieldingResumeFailure::Projection)
                }
                WindowBehavior::Repeated => {
                    visitor.visit(left, right);
                    visitor.visit(left, right);
                    Ok(true)
                }
            }
        }

        fn small_integer(
            &mut self,
            candidate: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            self.validate(candidate)?;
            Ok(Some(7))
        }

        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            unreachable!()
        }

        fn install_term_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            local_roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            self.install_attempts += 1;
            assert_eq!(local_roots, &[self.valid]);
            assert_eq!(target, YieldingBuildTarget::Retained(self.valid));
            if self.reject_install {
                return Err(YieldingResumeFailure::RootInventory);
            }
            assert!(self.installed_target.is_none());
            self.installed_target = Some(self.valid);
            Ok(())
        }

        fn install_return_root(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_length_badarg(
            &mut self,
            original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            self.validate(original)?;
            if self.reject_length_badarg {
                return Err(YieldingResumeFailure::Build);
            }
            self.length_badarg = Some(original);
            Ok(())
        }
    }

    #[test]
    fn projections_reject_foreign_roots_without_mutating_host_scratch() {
        let valid = root(1, 0, 1);
        let foreign = root(2, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
        };
        let mut context = YieldingResumeContext::new(&mut destination);

        assert_eq!(context.binary_len(valid).unwrap(), Some(4));
        assert_eq!(context.small_integer(valid).unwrap(), Some(7));
        let mut window = [0xa5; 2];
        assert!(context.copy_binary_window(valid, 1, &mut window).unwrap());
        assert_eq!(window, [20, 30]);

        let mut rejected = [0xa5; 2];
        assert_eq!(
            context.copy_binary_window(foreign, 1, &mut rejected),
            Err(YieldingResumeFailure::InvalidRoot)
        );
        assert_eq!(rejected, [0xa5; 2]);
        assert_eq!(
            context.binary_len(foreign),
            Err(YieldingResumeFailure::InvalidRoot)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
    }

    #[test]
    fn scoped_binary_window_enforces_the_backend_callback_protocol() {
        let valid = root(1, 0, 1);
        for (behavior, expected) in [
            (
                WindowBehavior::TrueWithoutVisit,
                YieldingResumeFailure::BackendInvariant,
            ),
            (
                WindowBehavior::FalseAfterVisit,
                YieldingResumeFailure::BackendInvariant,
            ),
            (
                WindowBehavior::ErrorAfterVisit,
                YieldingResumeFailure::BackendInvariant,
            ),
            (
                WindowBehavior::Repeated,
                YieldingResumeFailure::BackendInvariant,
            ),
        ] {
            let mut destination = ProjectionDestination {
                valid,
                length_badarg: None,
                reject_length_badarg: false,
                window_behavior: behavior,
                installed_target: None,
                install_attempts: 0,
                reject_install: false,
            };
            let mut context = YieldingResumeContext::new(&mut destination);
            let mut callbacks = 0;
            assert_eq!(
                context.with_binary_window(valid, 1, 2, |bytes| {
                    callbacks += 1;
                    assert_eq!(bytes, [20, 30]);
                }),
                Err(expected)
            );
            assert!(callbacks <= 1, "the HRTB callback remains one-shot");
            assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        }

        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Unavailable,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        let mut callbacks = 0;
        assert_eq!(
            context
                .with_binary_window(valid, 0, 4, |_| callbacks += 1)
                .unwrap(),
            None
        );
        assert_eq!(callbacks, 0);

        destination.window_behavior = WindowBehavior::Available;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context
                .with_binary_window(valid, 0, 0, |bytes| bytes.len())
                .unwrap(),
            Some(0)
        );
    }

    #[test]
    fn scoped_binary_window_pair_is_one_shot_and_allows_the_same_root() {
        let valid = root(1, 0, 1);
        let foreign = root(2, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context
                .with_binary_window_pair(valid, 0, valid, 2, 2, |left, right| {
                    (left.to_vec(), right.to_vec())
                })
                .unwrap(),
            Some((vec![10, 20], vec![30, 40]))
        );
        let mut callbacks = 0;
        assert_eq!(
            context.with_binary_window_pair(valid, 0, foreign, 0, 1, |_, _| {
                callbacks += 1;
            }),
            Err(YieldingResumeFailure::InvalidRoot)
        );
        assert_eq!(callbacks, 0);
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);

        for behavior in [
            WindowBehavior::TrueWithoutVisit,
            WindowBehavior::FalseAfterVisit,
            WindowBehavior::ErrorAfterVisit,
            WindowBehavior::Repeated,
        ] {
            destination.window_behavior = behavior;
            let mut context = YieldingResumeContext::new(&mut destination);
            let mut callbacks = 0;
            assert_eq!(
                context.with_binary_window_pair(valid, 0, valid, 0, 1, |_, _| {
                    callbacks += 1;
                }),
                Err(YieldingResumeFailure::BackendInvariant)
            );
            assert!(callbacks <= 1, "the paired HRTB callback remains one-shot");
        }

        destination.window_behavior = WindowBehavior::Unavailable;
        let mut context = YieldingResumeContext::new(&mut destination);
        let mut callbacks = 0;
        assert_eq!(
            context
                .with_binary_window_pair(valid, 0, valid, 0, 1, |_, _| callbacks += 1)
                .unwrap(),
            None
        );
        assert_eq!(callbacks, 0);
    }

    #[test]
    fn binary_window_root_replacement_ends_the_loan_before_install() {
        let valid = root(1, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
        };
        let mut callbacks = 0;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(
            context
                .replace_root_from_binary_window(
                    valid,
                    1,
                    2,
                    valid,
                    &[valid],
                    |bytes, builder, roots| {
                        callbacks += 1;
                        assert_eq!(bytes, [20, 30]);
                        let retained = roots.get(0).expect("one retained test root");
                        let mut tail = builder.existing(retained)?;
                        for &byte in bytes.iter().rev() {
                            let byte = builder.small(i64::from(byte))?;
                            tail = builder.cons(byte, tail)?;
                        }
                        builder.select_result(tail)
                    },
                )
                .unwrap()
        );
        assert_eq!(callbacks, 1);
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 1);
        assert_eq!(destination.installed_target, Some(valid));
    }

    #[test]
    fn binary_window_root_replacement_failures_leave_target_unpublished() {
        let valid = root(1, 0, 1);
        let foreign = root(2, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Unavailable,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
        };

        let mut callbacks = 0;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(
            !context
                .replace_root_from_binary_window(valid, 0, 4, valid, &[valid], |_, _, _| {
                    callbacks += 1;
                    Ok(())
                },)
                .unwrap()
        );
        assert_eq!(callbacks, 0);
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 0);
        assert_eq!(destination.installed_target, None);

        destination.window_behavior = WindowBehavior::Available;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context
                .replace_root_from_binary_window(foreign, 0, 1, valid, &[valid], |_, _, _| Ok(()),),
            Err(YieldingResumeFailure::InvalidRoot)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 0);
        assert_eq!(destination.installed_target, None);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.replace_root_from_binary_window(valid, 0, 1, valid, &[valid], |_, _, _| {
                Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)
            },),
            Err(YieldingResumeFailure::Build)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 0);
        assert_eq!(destination.installed_target, None);

        destination.reject_install = true;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.replace_root_from_binary_window(
                valid,
                0,
                1,
                valid,
                &[valid],
                |_, builder, roots| {
                    let retained = roots.get(0).expect("one retained test root");
                    let retained = builder.existing(retained)?;
                    builder.select_result(retained)
                },
            ),
            Err(YieldingResumeFailure::RootInventory)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 1);
        assert_eq!(destination.installed_target, None);
    }

    #[test]
    fn length_badarg_is_terminal_and_destination_failure_is_atomic() {
        let original = root(1, 0, 1);
        let mut destination = ProjectionDestination {
            valid: original,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        context.raise_length_badarg(original).unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Raised);
        assert_eq!(destination.length_badarg, Some(original));

        let mut rejecting = ProjectionDestination {
            valid: original,
            length_badarg: None,
            reject_length_badarg: true,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
        };
        let mut context = YieldingResumeContext::new(&mut rejecting);
        assert_eq!(
            context.raise_length_badarg(original),
            Err(YieldingResumeFailure::Build)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Failed);
        assert_eq!(rejecting.length_badarg, None);
    }

    struct SemanticDestination {
        root: YieldingRootId,
        reject_map: bool,
        map_calls: usize,
        error_calls: usize,
        reject_error: bool,
        crypto_errors: Vec<CryptoHashNifErrorKind>,
        reject_crypto_error: bool,
    }

    impl YieldingResumeDestination for SemanticDestination {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            unreachable!()
        }

        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_root(
            &mut self,
            source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            (source == self.root)
                .then_some(source)
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }

        fn release_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            (root == self.root)
                .then_some(())
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }

        fn roots_equal(
            &mut self,
            left: YieldingRootId,
            right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            Ok(left == self.root && right == self.root)
        }

        fn root_hash(&mut self, root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            (root == self.root)
                .then_some(1)
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }

        fn binary_len(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            Ok(None)
        }

        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            Ok(false)
        }

        fn small_integer(
            &mut self,
            root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            (root == self.root)
                .then_some(Some(17))
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }

        fn number(
            &mut self,
            root: YieldingRootId,
        ) -> Result<Option<dreamvm_term::RegionSetNumber>, YieldingResumeFailure> {
            (root == self.root)
                .then_some(Some(dreamvm_term::RegionSetNumber::Small(17)))
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }

        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            unreachable!()
        }

        fn open_map_snapshot(
            &mut self,
            map: YieldingRootId,
            _direction: YieldingMapSnapshotDirection,
            _role: YieldingMapSnapshotRole,
        ) -> Result<Option<YieldingMapSnapshotId>, YieldingResumeFailure> {
            if map != self.root {
                return Err(YieldingResumeFailure::InvalidRoot);
            }
            Ok(Some(YieldingMapSnapshotId::from_resident_parts(
                NonZeroU64::new(1).unwrap(),
                0,
                NonZeroU64::new(1).unwrap(),
            )))
        }

        fn install_canonical_map(
            &mut self,
            target: YieldingRootId,
            pairs: &[(YieldingRootId, YieldingRootId)],
        ) -> Result<(), YieldingResumeFailure> {
            assert_eq!(target, self.root);
            assert_eq!(pairs, &[(self.root, self.root)]);
            self.map_calls += 1;
            if self.reject_map {
                Err(YieldingResumeFailure::Allocation)
            } else {
                Ok(())
            }
        }

        fn install_term_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            _local_roots: &[YieldingRootId],
            _target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_return_root(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_error_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            local_roots: &[YieldingRootId],
        ) -> Result<(), YieldingResumeFailure> {
            assert_eq!(local_roots, &[self.root]);
            self.error_calls += 1;
            if self.reject_error {
                Err(YieldingResumeFailure::Build)
            } else {
                Ok(())
            }
        }

        fn install_crypto_hash_nif_error(
            &mut self,
            kind: CryptoHashNifErrorKind,
        ) -> Result<(), YieldingResumeFailure> {
            self.crypto_errors.push(kind);
            if self.reject_crypto_error {
                Err(YieldingResumeFailure::RootInventory)
            } else {
                Ok(())
            }
        }

        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }
    }

    #[test]
    fn semantic_projection_and_canonical_map_rejection_remain_retryable() {
        let root = root(1, 0, 1);
        let mut destination = SemanticDestination {
            root,
            reject_map: true,
            map_calls: 0,
            error_calls: 0,
            reject_error: false,
            crypto_errors: Vec::new(),
            reject_crypto_error: false,
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.number(root).unwrap(),
            Some(dreamvm_term::RegionSetNumber::Small(17))
        );
        assert_eq!(
            context.replace_root_with_canonical_map(root, &[(root, root)]),
            Err(YieldingResumeFailure::Allocation)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.map_calls, 1);

        destination.reject_map = false;
        let mut context = YieldingResumeContext::new(&mut destination);
        context
            .replace_root_with_canonical_map(root, &[(root, root)])
            .unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.map_calls, 2);
    }

    #[test]
    fn generic_late_error_rejection_marks_the_context_failed_without_double_install() {
        let root = root(1, 0, 1);
        let mut destination = SemanticDestination {
            root,
            reject_map: false,
            map_calls: 0,
            error_calls: 0,
            reject_error: true,
            crypto_errors: Vec::new(),
            reject_crypto_error: false,
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.raise_error(&[root], |builder, roots| {
                let reason = builder.existing(roots.get(0).unwrap())?;
                builder.select_result(reason)
            }),
            Err(YieldingResumeFailure::Build)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Failed);
        assert_eq!(destination.error_calls, 1);
    }

    #[test]
    fn crypto_private_nif_error_refusal_restores_active_for_exact_retry() {
        let mut destination = SemanticDestination {
            root: root(1, 0, 1),
            reject_map: false,
            map_calls: 0,
            error_calls: 0,
            reject_error: false,
            crypto_errors: Vec::new(),
            reject_crypto_error: true,
        };
        let kind = CryptoHashNifErrorKind::XofLowLevel;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.raise_crypto_hash_nif_error(kind),
            Err(YieldingResumeFailure::RootInventory)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);

        destination.reject_crypto_error = false;
        let mut context = YieldingResumeContext::new(&mut destination);
        context.raise_crypto_hash_nif_error(kind).unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Raised);
        assert_eq!(destination.crypto_errors, [kind, kind]);
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_stateless_registration_source_guard {
    #[test]
    fn legacy_stateless_types_constructor_and_inventory_are_cfg_excluded() {
        let source = include_str!("lib.rs");
        let production = source
            .split_once(
                "#[cfg(all(test, feature = \"term-heap-kernel-migration\"))]\nmod selected_stateless_registration_source_guard",
            )
            .expect("selected source guard follows production definitions")
            .0;
        let gate = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";

        for (declaration, gated_declaration) in [
            (
                "pub type BifFn = fn(args: &[dreamvm_term::Term]) -> NativeOutcome;",
                format!(
                    "{gate}\npub type BifFn = fn(args: &[dreamvm_term::Term]) -> NativeOutcome;"
                ),
            ),
            (
                "pub struct BifRegistration",
                format!("{gate}\n#[derive(Clone, Copy)]\npub struct BifRegistration"),
            ),
            (
                "impl BifRegistration",
                format!("{gate}\nimpl BifRegistration"),
            ),
            (
                "inventory::collect!(BifRegistration);",
                format!("{gate}\ninventory::collect!(BifRegistration);"),
            ),
        ] {
            assert!(
                production.contains(&gated_declaration),
                "{declaration} must be immediately cfg-excluded from the selected feature",
            );
            assert_eq!(
                production.matches(declaration).count(),
                1,
                "legacy declaration must have no selected duplicate",
            );
        }

        let implementation = production
            .split_once("impl BifRegistration")
            .expect("legacy registration implementation")
            .1
            .split_once("inventory::collect!(BifRegistration);")
            .expect("legacy inventory collection")
            .0;
        assert!(implementation.contains("pub const fn manual("));
    }
}
