#![warn(missing_docs)]

//! BEAM exception ownership and selected native continuation protocols.
//!
//! [`ResidentException`] retains process-local roots under the complete root
//! inventory. [`OwnedException`] transfers one detached role cohort for later
//! atomic installation. Yielding and asynchronous recipes retain typed host
//! state and publish through single-use destination contexts.
//!
//! OTP reason codes and stacktrace metadata remain in [`ExceptionFlags`],
//! [`StackTrace`], and [`ResidentExceptionInstallMetadata`].

mod app_env;
mod catch_frame;
mod class;
mod exception;
mod flags;
#[doc(hidden)]
pub mod resume;
mod stack_trace;

pub use app_env::AppEnvLookupError;
pub use catch_frame::CatchFrame;
pub use class::Class;
#[doc(hidden)]
pub use exception::{
    OwnedException, OwnedExceptionConstructionRejection, OwnedExceptionResidentInstallParts,
    OwnedExceptionTermLayout, OwnedExceptionTermLayoutRejection, OwnedExceptionTermRole,
    OwnedExceptionTermRoleIter, RESIDENT_EXCEPTION_TERM_CAPACITY, ResidentException,
    ResidentExceptionInstallMetadata,
};
pub use flags::ExceptionFlags;
pub use stack_trace::{Location, StackFrame, StackTrace};

/// Exact structured failures emitted by crypto's hash private NIFs.
///
/// This closed purpose type carries only pinned scalar metadata. The selected
/// scheduler joins it with the retained private-NIF identity and original
/// argument roots when it installs the reason and synthetic top frame.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CryptoHashNifErrorKind {
    /// `hash_nif/2` received an unknown digest type.
    OneShotBadDigestType,
    /// `hash_nif/2` received data that is not iodata.
    OneShotNotIolist,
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

impl CryptoHashNifErrorKind {
    /// Private NIF function that owns this failure.
    #[must_use]
    pub const fn function(self) -> &'static str {
        match self {
            Self::OneShotBadDigestType | Self::OneShotNotIolist => "hash_nif",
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
            Self::OneShotBadDigestType | Self::OneShotNotIolist => 2,
            Self::InitBadDigestType | Self::FinalBadState => 1,
            Self::UpdateBadState | Self::XofBadState | Self::XofBadLength | Self::XofLowLevel => 2,
        }
    }

    /// First element of the raw NIF reason tuple.
    #[must_use]
    pub const fn reason_id(self) -> &'static str {
        match self {
            Self::XofLowLevel => "error",
            Self::OneShotBadDigestType | Self::OneShotNotIolist => "badarg",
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
            Self::OneShotBadDigestType => 0,
            Self::OneShotNotIolist => 1,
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
            Self::OneShotBadDigestType => 111,
            Self::OneShotNotIolist => 118,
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
            Self::OneShotBadDigestType => "Bad digest type",
            Self::OneShotNotIolist => "Not iolist",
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
#[doc(hidden)]
pub type TrapFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = TrapCompletion> + Send + 'static>>;

/// Process-independent completion of one parked native call.
#[doc(hidden)]
#[must_use = "a trap completion must be installed, resumed, or retired"]
pub enum TrapCompletion {
    /// Typed data or detached resources require destination-scoped building.
    Resume(Box<dyn ResumeRecipe + Send>),
}

/// Exact retained Rustler worker purpose resumed by its caller scheduler.
///
/// This coordinate carries no term, process pointer or heap capability.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RustlerCallResumeRequest {
    generation: core::num::NonZeroU64,
}

impl RustlerCallResumeRequest {
    /// Bind the nonwrapping generation reserved by the interpreter holder.
    #[must_use]
    pub const fn new(generation: core::num::NonZeroU64) -> Self {
        Self { generation }
    }
    /// Read the exact retained callback generation.
    #[must_use]
    pub const fn generation(self) -> core::num::NonZeroU64 {
        self.generation
    }
}

/// Single-use destination-scoped continuation for one native completion.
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
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MailboxMessagePath {
    indices: [usize; 4],
    len: u8,
}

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
#[doc(hidden)]
#[must_use = "a mailbox resume request must publish, retry, or retire"]
pub struct MailboxResumeRequest {
    retirement: Box<dyn MailboxResumeRecipe + Send>,
    terminal: MailboxResumeTerminal,
}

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
#[doc(hidden)]
#[must_use = "a mailbox resume disposition must be observed"]
pub struct MailboxResumeDisposition {
    retry: Option<MailboxResumeRequest>,
}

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
#[doc(hidden)]
pub struct MailboxMessageResumeContext<'resume> {
    destination: &'resume mut dyn MailboxResumeDestination,
    terminal: ResumeContextTerminal,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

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
    ///
    /// # Errors
    ///
    /// Returns the destination failure if the requested matched-message path cannot be projected.
    pub fn tuple_arity(
        &mut self,
        path: MailboxMessagePath,
    ) -> Result<Option<usize>, ResumeFailure> {
        self.destination.tuple_arity(path)
    }

    /// Observe atom identity without exposing the matched resident value.
    ///
    /// # Errors
    ///
    /// Returns the destination failure if the requested matched-message path cannot be projected.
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
    ///
    /// # Errors
    ///
    /// Rejects a repeated terminal attempt or propagates a final destination failure.
    /// A transient prepublication refusal returns an intact retry disposition.
    pub fn return_message_role(
        &mut self,
        retirement: Box<dyn MailboxResumeRecipe + Send>,
        path: MailboxMessagePath,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        self.install(retirement, MailboxResumeTerminal::MessageRole(path))
    }

    /// Build one result around an exact role of the matched message.
    ///
    /// # Errors
    ///
    /// Rejects a repeated terminal attempt or propagates a final destination failure.
    /// A transient prepublication refusal returns an intact retry disposition.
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
    ///
    /// # Errors
    ///
    /// Rejects a repeated terminal attempt or propagates a final destination failure.
    /// A transient prepublication refusal returns an intact retry disposition.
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
#[doc(hidden)]
pub struct MailboxResumeContext<'resume> {
    destination: &'resume mut dyn MailboxResumeDestination,
    terminal: ResumeContextTerminal,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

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
    ///
    /// # Errors
    ///
    /// Rejects a repeated terminal attempt or propagates a final destination failure.
    /// A transient prepublication refusal returns an intact retry disposition.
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
    ///
    /// # Errors
    ///
    /// Rejects a repeated terminal attempt or propagates a final destination failure.
    /// A transient prepublication refusal returns an intact retry disposition.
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
#[doc(hidden)]
#[must_use = "a mailbox await start must install or retire"]
pub struct MailboxAwaitStart {
    target: dreamvm_term::Pid,
    timeout_ms: Option<u64>,
    recipe: Box<dyn MailboxResumeRecipe + Send>,
}

impl MailboxAwaitStart {
    /// Form one rootless mailbox await before any alias or monitor is minted.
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
#[doc(hidden)]
#[must_use = "a filename warning must settle with its list_dir return"]
pub struct FilenameWarning {
    caller: dreamvm_term::Pid,
    raw_name: Box<[u8]>,
}

impl FilenameWarning {
    /// Form one process-independent warning description.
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
#[doc(hidden)]
#[must_use = "a list_dir resume request must publish, retry, or retire"]
pub struct PrimFileListDirResumeRequest {
    warnings: Vec<FilenameWarning>,
    return_source: Box<dyn PrimFileListDirReturnPlan + Send>,
}

impl PrimFileListDirResumeRequest {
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
    pub fn warnings(&self) -> &[FilenameWarning] {
        &self.warnings
    }

    /// Seal one thread-bound return plan for the current attempt.
    ///
    /// # Errors
    ///
    /// Propagates the retained source's build-plan preparation rejection.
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
#[doc(hidden)]
#[must_use = "a list_dir destination rejection must retry or settle"]
pub enum PrimFileListDirResumeRejection {
    /// A transient preparation refusal retains the exact rootless request.
    Retry(PrimFileListDirResumeRequest),
    /// The request reached a final typed failure and has already retired.
    Failed(ResumeFailure),
}

impl PrimFileListDirResumeRejection {
    /// Retain the exact request for another scheduler-owned attempt.
    pub fn retry(request: PrimFileListDirResumeRequest) -> Self {
        Self::Retry(request)
    }

    /// Record one final failure after the request has retired.
    pub fn failed(failure: ResumeFailure) -> Self {
        Self::Failed(failure)
    }
}

/// Loader operation named in an OTP `check_file_result/3` report.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoaderFileOperation {
    /// `erl_prim_loader:get_file/1`.
    GetFile,
    /// `erl_prim_loader:list_dir/1`.
    ListDir,
}

impl LoaderFileOperation {
    /// Return the atom name printed by the pinned OTP report.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GetFile => "get_file",
            Self::ListDir => "list_dir",
        }
    }
}

/// Rootless description of one loader file error reported to `logger`.
#[doc(hidden)]
pub struct LoaderFileError {
    caller: dreamvm_term::Pid,
    target: Box<str>,
    reason: Box<str>,
    operation: LoaderFileOperation,
}

impl LoaderFileError {
    /// Retain the original caller, requested filename, and POSIX atom name.
    #[must_use]
    pub fn new(
        caller: dreamvm_term::Pid,
        target: Box<str>,
        reason: Box<str>,
        operation: LoaderFileOperation,
    ) -> Self {
        Self {
            caller,
            target,
            reason,
            operation,
        }
    }

    /// Borrow the host-only fields for one destination preparation attempt.
    #[must_use]
    pub fn parts(&self) -> (&dreamvm_term::Pid, &str, &str) {
        (&self.caller, &self.target, &self.reason)
    }

    /// Return the exact public loader operation whose failure is reported.
    #[must_use]
    pub const fn operation(&self) -> LoaderFileOperation {
        self.operation
    }
}

/// Process-independent result recipe paired with one loader error event.
#[doc(hidden)]
pub trait LoaderFileReturnPlan: Send + 'static {
    /// Seal a fresh rootless plan for this destination attempt.
    fn prepare_plan(
        &self,
    ) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection>;
}

/// Retry-owned loader error and return source, with no resident or term word.
#[doc(hidden)]
#[must_use = "a loader file request must publish, retry, or retire"]
pub struct LoaderFileResumeRequest {
    error: LoaderFileError,
    return_source: Box<dyn LoaderFileReturnPlan + Send>,
}

impl LoaderFileResumeRequest {
    fn new(error: LoaderFileError, return_source: Box<dyn LoaderFileReturnPlan + Send>) -> Self {
        Self {
            error,
            return_source,
        }
    }

    /// Inspect the immutable error event without consuming the retry owner.
    #[must_use]
    pub fn error(&self) -> &LoaderFileError {
        &self.error
    }

    /// Seal the rootless return plan for one destination attempt.
    ///
    /// # Errors
    ///
    /// Propagates the retained source's build-plan preparation rejection.
    pub fn prepare_return_plan(
        &self,
    ) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection>
    {
        self.return_source.prepare_plan()
    }
}

/// Recoverable refusal or final typed failure of the loader error terminal.
#[doc(hidden)]
#[must_use = "a loader file destination rejection must retry or settle"]
pub enum LoaderFileResumeRejection {
    /// No source or publication changed; retry the exact request.
    Retry(LoaderFileResumeRequest),
    /// The request reached a final destination failure.
    Failed(ResumeFailure),
}

impl LoaderFileResumeRejection {
    /// Retain the whole request after a transient preparation refusal.
    pub fn retry(request: LoaderFileResumeRequest) -> Self {
        Self::Retry(request)
    }

    /// Record one final failure after the request retired.
    pub fn failed(failure: ResumeFailure) -> Self {
        Self::Failed(failure)
    }
}

/// Completed host outcome for one parked `display_string/2` request.
///
/// Its existing yielding holder retains the original arguments and prepared
/// `true`. This value carries no term owner and cannot repeat host output.
#[doc(hidden)]
#[derive(Clone)]
pub enum DisplayStringCompletion {
    /// Every requested byte was written or injected successfully.
    Written,
    /// The host operation failed with the exact POSIX cause.
    PosixFailure(erly_symbols::Atom),
    /// The existing blocking worker could not complete its request.
    WorkerUnavailable,
}

/// Scheduler-owned destination operations for one native resume.
///
/// Implementations join the exact current resident, its complete root
/// inventory, atom authority, and unpublished output slot. Generic native and
/// fiber traps publish X0; a direct ProcessBIF first validates its saved X0
/// continuation through the same destination implementation. Rejection leaves
/// every resident root and heap-policy word unchanged.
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

    /// Atomically import ordered owned roles and build their enclosing result.
    fn install_return_owned_terms_build(
        &mut self,
        _values: Vec<dreamvm_term::OwnedTerm>,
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

    /// Publish one loader error report before its caller return is runnable.
    fn install_loader_file_return(
        &mut self,
        _request: LoaderFileResumeRequest,
    ) -> Result<(), LoaderFileResumeRejection> {
        Err(LoaderFileResumeRejection::Failed(ResumeFailure::new(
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

    /// Settle one display-string host outcome against its retained yielding
    /// holder, retiring that holder only after the destination commits.
    fn install_display_string_completion(
        &mut self,
        _completion: DisplayStringCompletion,
    ) -> Result<(), ResumeFailure> {
        Err(ResumeFailure::new(ResumeFailureKind::Install, false))
    }

    /// Restore the once-only worker outcome in the exact retained Rustler call.
    fn install_rustler_call_completion(
        &mut self,
        _request: RustlerCallResumeRequest,
    ) -> Result<(), ResumeFailure> {
        Err(ResumeFailure::new(ResumeFailureKind::Install, false))
    }

    /// Restore the exact yielding wrapper after its trace permission wait.
    fn install_trace_admission_ready(&mut self) -> Result<(), ResumeFailure> {
        Err(ResumeFailure::new(ResumeFailureKind::Install, false))
    }

    /// Restore a completed regex worker's bounded result builder into its
    /// existing parked yielding holder without publishing a return value.
    fn install_regex_continuation(
        &mut self,
        _continuation: Box<dyn YieldingBifContinuation + Send>,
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
#[doc(hidden)]
pub struct ResumeContext<'resume> {
    destination: &'resume mut dyn ResumeDestination,
    terminal: ResumeContextTerminal,
    reductions: u32,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Scheduler-observed terminal state of one destination-scoped resume.
///
/// The context owns this latch independently of the disposition returned to
/// recipe code. Once a destination reports a committed return, dropping that
/// disposition or subsequently returning an error cannot hide publication
/// from the scheduler.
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
    /// The destination restored its retained regex or Rustler result purpose.
    Continued,
}

impl<'resume> ResumeContext<'resume> {
    /// Restore an admitted Rustler outcome before bounded terminal construction.
    ///
    /// The exact destination checks the retained generation and executable
    /// owner. No callback executes and no result value is published here.
    ///
    /// # Errors
    ///
    /// Rejects a repeated terminal attempt or a destination refusal of the retained
    /// Rustler completion and its generation or executable owner.
    pub fn resume_rustler_call(
        &mut self,
        request: RustlerCallResumeRequest,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination.install_rustler_call_completion(request)?;
        self.terminal = ResumeContextTerminal::Continued;
        Ok(ResumeDisposition {
            kind: ResumeDispositionKind::Continued,
        })
    }

    /// Resume a retained trace parser after its exact permission becomes available.
    ///
    /// # Errors
    /// Rejects a missing or incompatible parked wrapper.
    pub fn resume_trace_admission(&mut self) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination.install_trace_admission_ready()?;
        self.terminal = ResumeContextTerminal::Continued;
        Ok(ResumeDisposition {
            kind: ResumeDispositionKind::Continued,
        })
    }

    /// Restore one completed regex result builder without repeating engine work.
    ///
    /// # Errors
    ///
    /// Rejects a missing, stale, or incompatible parked holder. Installation
    /// consumes the completed builder and requires no destination allocation.
    pub fn resume_regex_continuation(
        &mut self,
        continuation: Box<dyn YieldingBifContinuation + Send>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination.install_regex_continuation(continuation)?;
        self.terminal = ResumeContextTerminal::Continued;
        Ok(ResumeDisposition {
            kind: ResumeDispositionKind::Continued,
        })
    }

    /// Bind one exact scheduler destination for a single resume attempt.
    #[must_use]
    pub fn new(destination: &'resume mut dyn ResumeDestination) -> Self {
        Self {
            destination,
            terminal: ResumeContextTerminal::Unattempted,
            reductions: 0,
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Retain completed work for the exact process that resumes this recipe.
    ///
    /// The scheduler consumes this charge even when later publication fails or
    /// recipe code unwinds. Charges saturate rather than wrap.
    #[doc(hidden)]
    pub fn charge_reductions(&mut self, reductions: u32) {
        self.reductions = self.reductions.saturating_add(reductions);
    }

    /// Consume the completed-work charge before inspecting the terminal latch.
    #[doc(hidden)]
    pub fn take_reductions(&mut self) -> u32 {
        core::mem::take(&mut self.reductions)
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

    /// Publish a rootless result while retaining its completed source on a
    /// prepublication resource refusal.
    ///
    /// The recipe must own only source-free data and reconstruct the same
    /// result on retry. The destination has not committed when it reports a
    /// retryable refusal; the scheduler parks the returned recipe again.
    ///
    /// # Errors
    ///
    /// Returns a settled failure when the destination disappeared, an owner
    /// retired with an incident, or the build violated its contract.
    pub fn return_term_or_retry(
        &mut self,
        recipe: Box<dyn ResumeRecipe + Send>,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.term_or_retry(None, recipe, build)
    }

    /// Publish a rootless exception while retaining its completed reason on a
    /// prepublication resource refusal.
    ///
    /// # Errors
    ///
    /// Returns a settled failure for an unavailable destination, contained
    /// retirement incident, or invalid build contract.
    pub fn raise_term_or_retry(
        &mut self,
        class: Class,
        recipe: Box<dyn ResumeRecipe + Send>,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.term_or_retry(Some(class), recipe, build)
    }

    fn term_or_retry(
        &mut self,
        class: Option<Class>,
        recipe: Box<dyn ResumeRecipe + Send>,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        use dreamvm_term::RegionSetTermBuildRejection as BuildRejection;

        self.begin_attempt()?;
        let plan = match dreamvm_term::PreparedTermBuildPlan::build(0, build) {
            Ok(plan) => plan,
            Err(BuildRejection::Allocation | BuildRejection::Capacity) => {
                self.terminal = ResumeContextTerminal::Unattempted;
                return Ok(ResumeDisposition::retry(recipe));
            }
            Err(_) => return Err(ResumeFailure::new(ResumeFailureKind::Build, false)),
        };
        let installed = match class {
            Some(class) => self.destination.install_raise_term(class, plan),
            None => self.destination.install_return_term(plan),
        };
        match installed {
            Ok(()) => {
                self.terminal = if class.is_some() {
                    ResumeContextTerminal::Raised
                } else {
                    ResumeContextTerminal::Returned
                };
                Ok(if class.is_some() {
                    ResumeDisposition::committed_raise()
                } else {
                    ResumeDisposition::committed_return()
                })
            }
            Err(failure)
                if !failure.retirement_incident()
                    && matches!(
                        failure.kind(),
                        ResumeFailureKind::Resource
                            | ResumeFailureKind::RootInventory
                            | ResumeFailureKind::AtomResolution
                            | ResumeFailureKind::Build
                            | ResumeFailureKind::Install
                    ) =>
            {
                self.terminal = ResumeContextTerminal::Unattempted;
                Ok(ResumeDisposition::retry(recipe))
            }
            Err(failure) => Err(failure),
        }
    }

    /// Settle completed display-string output without repeating its host
    /// effect when terminal preparation refuses resources.
    ///
    /// The existing yielding holder keeps the original arguments and prepared
    /// `true` through a retry. A successful destination retires it atomically
    /// with return or exception publication.
    ///
    /// # Errors
    ///
    /// Returns a settled failure for an unavailable destination, contained
    /// retirement incident, or invalid retained holder.
    pub fn settle_display_string_or_retry(
        &mut self,
        recipe: Box<dyn ResumeRecipe + Send>,
        completion: DisplayStringCompletion,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        let written = matches!(completion, DisplayStringCompletion::Written);
        match self
            .destination
            .install_display_string_completion(completion)
        {
            Ok(()) => {
                self.terminal = if written {
                    ResumeContextTerminal::Returned
                } else {
                    ResumeContextTerminal::Raised
                };
                Ok(if written {
                    ResumeDisposition::committed_return()
                } else {
                    ResumeDisposition::committed_raise()
                })
            }
            Err(failure)
                if !failure.retirement_incident()
                    && matches!(
                        failure.kind(),
                        ResumeFailureKind::Resource
                            | ResumeFailureKind::RootInventory
                            | ResumeFailureKind::AtomResolution
                            | ResumeFailureKind::Build
                            | ResumeFailureKind::Install
                    ) =>
            {
                self.terminal = ResumeContextTerminal::Unattempted;
                Ok(ResumeDisposition::retry(recipe))
            }
            Err(failure) => Err(failure),
        }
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

    /// Install a completed rootless result, retaining its recipe on resource refusal.
    ///
    /// The recipe must reconstruct only the completed result, never its host
    /// operation. Nonresource plan rejections and destination disappearance
    /// remain failure terminals.
    #[doc(hidden)]
    pub fn return_prepared_term_or_retry(
        &mut self,
        recipe: Box<dyn ResumeRecipe + Send>,
        plan: Result<
            dreamvm_term::PreparedTermBuildPlan,
            dreamvm_term::RegionSetTermBuildRejection,
        >,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.prepared_term_or_retry(recipe, None, plan)
    }

    /// Publish the completed PG unsubscribe result with its mailbox flush.
    /// Resource refusal retains the completed recipe without unsubscribing again.
    #[doc(hidden)]
    pub fn return_pg_demonitor_or_retry(
        &mut self,
        recipe: Box<dyn ResumeRecipe + Send>,
        reference: dreamvm_term::Ref,
        plan: Result<
            dreamvm_term::PreparedTermBuildPlan,
            dreamvm_term::RegionSetTermBuildRejection,
        >,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.prepared_term_or_retry(recipe, Some(reference), plan)
    }

    fn prepared_term_or_retry(
        &mut self,
        recipe: Box<dyn ResumeRecipe + Send>,
        reference: Option<dreamvm_term::Ref>,
        plan: Result<
            dreamvm_term::PreparedTermBuildPlan,
            dreamvm_term::RegionSetTermBuildRejection,
        >,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        let plan = match plan {
            Ok(plan) => plan,
            Err(
                dreamvm_term::RegionSetTermBuildRejection::Allocation
                | dreamvm_term::RegionSetTermBuildRejection::Capacity,
            ) => {
                self.terminal = ResumeContextTerminal::Unattempted;
                return Ok(ResumeDisposition::retry(recipe));
            }
            Err(_) => return Err(ResumeFailure::new(ResumeFailureKind::Build, false)),
        };
        let result = match reference {
            Some(reference) => self
                .destination
                .install_pg_demonitor_return(reference, plan),
            None => self.destination.install_return_term(plan),
        };
        match result {
            Ok(()) => {
                self.terminal = ResumeContextTerminal::Returned;
                Ok(ResumeDisposition::committed_return())
            }
            Err(failure)
                if !failure.retirement_incident()
                    && failure.kind() == ResumeFailureKind::Resource =>
            {
                self.terminal = ResumeContextTerminal::Unattempted;
                Ok(ResumeDisposition::retry(recipe))
            }
            Err(failure) => Err(failure),
        }
    }

    /// Settle one selected `prim_file:list_dir/1` return and its ordered
    /// best-effort logger warnings as one destination transaction.
    ///
    /// A transient destination refusal produces a retry disposition that owns
    /// the same rootless request. The trap body and filesystem operation are
    /// never replayed.
    ///
    /// # Errors
    ///
    /// Rejects a repeated terminal attempt or propagates a final destination failure.
    /// A transient refusal retains the request in a retry disposition.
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

    /// Settle the loader error event and its bare `error` return together.
    ///
    /// # Errors
    ///
    /// Rejects a repeated terminal attempt or propagates a final destination failure.
    /// A transient refusal retains the request in a retry disposition.
    pub fn return_loader_file_error(
        &mut self,
        error: LoaderFileError,
        return_source: Box<dyn LoaderFileReturnPlan + Send>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.return_loader_file_error_request(LoaderFileResumeRequest::new(error, return_source))
    }

    fn return_loader_file_error_request(
        &mut self,
        request: LoaderFileResumeRequest,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        match self.destination.install_loader_file_return(request) {
            Ok(()) => {
                self.terminal = ResumeContextTerminal::Returned;
                Ok(ResumeDisposition::committed_return())
            }
            Err(LoaderFileResumeRejection::Retry(request)) => {
                self.terminal = ResumeContextTerminal::Unattempted;
                Ok(ResumeDisposition::retry(Box::new(LoaderFileRetryRecipe {
                    request,
                })))
            }
            Err(LoaderFileResumeRejection::Failed(failure)) => Err(failure),
        }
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

    /// Import immutable source roles while building their destination envelope.
    ///
    /// Plan construction precedes the single-use terminal. The destination
    /// imports every source and its complete resident inventory atomically.
    ///
    /// # Errors
    ///
    /// Returns a typed build or destination rejection without publishing a
    /// partial envelope. A second terminal operation rejects.
    pub fn return_owned_terms_build(
        &mut self,
        values: Vec<dreamvm_term::OwnedTerm>,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let plan = dreamvm_term::PreparedTermBuildPlan::build(values.len(), build)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::Build, false))?;
        self.begin_attempt()?;
        self.destination
            .install_return_owned_terms_build(values, plan)?;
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
#[doc(hidden)]
#[must_use = "the scheduler must settle the resumed resident terminal"]
pub struct ResumeDisposition {
    kind: ResumeDispositionKind,
}

enum ResumeDispositionKind {
    Returned,
    Raised,
    Continued,
    Retry(Box<dyn ResumeRecipe + Send>),
}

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

    /// Whether the destination restored a bounded yielding result builder.
    #[must_use]
    pub fn continued(&self) -> bool {
        matches!(self.kind, ResumeDispositionKind::Continued)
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
            ResumeDispositionKind::Returned
            | ResumeDispositionKind::Raised
            | ResumeDispositionKind::Continued => None,
        }
    }
}

struct PrimFileListDirRetryRecipe {
    request: PrimFileListDirResumeRequest,
}

struct LoaderFileRetryRecipe {
    request: LoaderFileResumeRequest,
}

impl ResumeRecipe for LoaderFileRetryRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_loader_file_error_request(self.request)
    }
}

impl ResumeRecipe for PrimFileListDirRetryRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_prim_file_list_dir_request(self.request)
    }
}

/// Scalar failure category from one consumed resume transaction.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeFailureKind {
    /// Fallible allocation or storage admission refused before publication.
    Resource,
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
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResumeFailure {
    kind: ResumeFailureKind,
    retirement_incident: bool,
}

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

#[cfg(test)]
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
        regex_continuation: Option<Box<dyn YieldingBifContinuation + Send>>,
    }

    impl ResumeDestination for Destination {
        fn install_regex_continuation(
            &mut self,
            continuation: Box<dyn YieldingBifContinuation + Send>,
        ) -> Result<(), ResumeFailure> {
            if self.reject {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            self.regex_continuation = Some(continuation);
            Ok(())
        }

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

    struct RegexResultBuilder;

    impl YieldingBifContinuation for RegexResultBuilder {
        fn resume(
            &mut self,
            _context: &mut YieldingResumeContext<'_>,
        ) -> Result<YieldingBifStep, YieldingResumeFailure> {
            Ok(YieldingBifStep::Yielded { reductions: 0 })
        }
    }

    #[test]
    fn regex_completion_restores_builder_without_claiming_return_publication() {
        let mut destination = Destination::default();
        let mut context = ResumeContext::new(&mut destination);
        let disposition = context
            .resume_regex_continuation(Box::new(RegexResultBuilder))
            .expect("completed builder installs");
        assert!(disposition.continued());
        assert!(!disposition.returned());
        assert!(!disposition.raised());
        drop(disposition);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Continued);
        assert!(destination.regex_continuation.is_some());
        assert_eq!(destination.terms, 0);

        destination.reject = true;
        let mut context = ResumeContext::new(&mut destination);
        assert!(
            context
                .resume_regex_continuation(Box::new(RegexResultBuilder))
                .is_err()
        );
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Failed);
    }

    #[test]
    fn resume_context_is_thread_bound() {
        require_not_impl!(ResumeContext<'static>, Send);
        require_not_impl!(ResumeContext<'static>, Sync);
        require_not_impl!(MailboxResumeContext<'static>, Send);
        require_not_impl!(MailboxMessageResumeContext<'static>, Send);
    }
}

/// One completed slice of a process-owned yielding BIF.
///
/// `reductions` describes continuation-owned work that has already happened
/// in this slice. The interpreter charges it before either yielding again or
/// exposing the final value/exception. Destination operations separately
/// charge their completed build, inventory, and ready-snapshot work; that work
/// must not also appear in this field. Unfinished work is never billed
/// speculatively.
#[doc(hidden)]
pub enum YieldingBifStep {
    /// More CPU work remains; keep the continuation on the process and put the
    /// process back on its run queue.
    Yielded { reductions: u32 },
    /// The native call atomically published its selected return or exception.
    Complete { reductions: u32 },
    /// The selected continuation completed every process-root projection and
    /// transferred plain host sources into one cancellable async trap.
    Trap { future: TrapFuture, reductions: u32 },
    /// Park one display-string worker while the existing yielding holder
    /// retains its original BIF arguments and prepared success atom.
    DisplayStringTrap {
        future: TrapFuture,
        reductions: u32,
        prepared_true: YieldingRootId,
    },
    /// Park one regex worker while its existing holder retains every argument
    /// and result role. Completion restores a bounded builder to that holder.
    RegexTrap { future: TrapFuture, reductions: u32 },
}

/// Opaque identity of one process-resident root retained by a yielding BIF.
///
/// The identity is inert outside the exact resident wrapper that minted it.
/// It carries no execution word, address, heap identity, or projection
/// capability. Slot and wrapper generations prevent stale IDs from naming a
/// later occupant of the same slab slot.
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
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct YieldingMapSnapshotId {
    wrapper_generation: core::num::NonZeroU64,
    slot_index: usize,
    slot_generation: core::num::NonZeroU64,
}

/// Source of one initial root in a newly admitted yielding continuation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingRootSeed {
    /// Retain one argument from the exact native call's argument cohort.
    Argument(usize),
    /// Mint the exact resident owner's inert nil word.
    Nil,
}

/// Admission recipe for one process-owned immutable map snapshot.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YieldingMapSnapshotSeed {
    map_root_index: usize,
    direction: YieldingMapSnapshotDirection,
    role: YieldingMapSnapshotRole,
}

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
/// continuation. Recipes are `Send` so the complete stopped resident can move
/// before binding. They do not require `Sync`, own no heap or projection, and
/// bind only to freshly minted IDs under the destination's canonical RunLease.
#[doc(hidden)]
pub trait YieldingBifSeed: Send + 'static {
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

/// Inert custody of an unchanged rootless yielding admission recipe.
///
/// This carrier exposes no seed selection, binding, root ID or resume operation.
/// The complete stopped interpreter restores it only after its original heap
/// has been installed under the destination scheduler's canonical ownership.
#[doc(hidden)]
#[must_use = "yielding admission custody must restore or retire"]
pub struct YieldingBifStartTransfer {
    seed: Box<dyn YieldingBifSeed>,
}

impl YieldingBifStartTransfer {
    /// Recover the original unpublished recipe after complete owner installation.
    /// This mints no root ID or continuation context.
    #[doc(hidden)]
    pub fn restore(self) -> YieldingBifStart {
        YieldingBifStart {
            seed: self.seed,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

/// Move-only unpublished admission for one selected yielding BIF.
#[doc(hidden)]
#[must_use = "a yielding admission must be installed or retired"]
pub struct YieldingBifStart {
    seed: Box<dyn YieldingBifSeed>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl YieldingBifStart {
    /// Withdraw the exact rootless seed without creating binding authority.
    #[doc(hidden)]
    pub fn into_transfer(self) -> YieldingBifStartTransfer {
        YieldingBifStartTransfer { seed: self.seed }
    }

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
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingEquality {
    /// Exact equality (`=:=`).
    Exact,
    /// Arithmetic-equivalent equality (`==`).
    Equivalent,
}

/// BEAM semantic relation advanced by one bounded yielding continuation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingSemanticPurpose {
    /// Exact equality (`=:=`).
    ExactEquality,
    /// Arithmetic-equivalent equality (`==`).
    EquivalentEquality,
    /// Arithmetic term order used by `<`, `>`, `=<`, and `>=`.
    ArithmeticOrder,
    /// Exact total term order used by `erts_internal:cmp_term/2`.
    TotalOrder,
    /// Canonical DREAM exact-key hash of the retained left operand.
    ExactHash,
}

/// Completed result of one yielding semantic pair operation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingSemanticResult {
    Equality(bool),
    Ordering(core::cmp::Ordering),
    /// The canonical exact-key hash from the existing semantic workspace.
    Hash(u64),
}

/// Progress from one bounded yielding semantic pair operation.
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
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingPortableHashAlgorithm {
    /// `erlang:phash2/1,2`.
    Hash2,
    /// Legacy `erlang:phash/2`.
    Legacy,
}

/// Progress from one bounded resident portable-hash slice.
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
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct YieldingEtfEncodeOptions {
    pub minor_version: YieldingEtfMinorVersion,
    pub compression: Option<u8>,
    pub deterministic: bool,
    pub local: bool,
}

/// Scalar options retained by a selected yielding ETF decoder.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YieldingEtfDecodeOptions {
    pub safe: bool,
    pub used: bool,
    pub max_term_depth: u32,
    pub max_term_size: usize,
}

impl Default for YieldingEtfDecodeOptions {
    fn default() -> Self {
        Self {
            safe: false,
            used: false,
            max_term_depth: u32::MAX,
            max_term_size: usize::MAX,
        }
    }
}

/// Qualification of one retained canonical-map pair cohort.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingCanonicalMapOrder {
    /// Source order; the destination sorts exact keys and retains last values.
    SourceOrder,
    /// The producer has boundedly qualified strictly ascending unique exact keys.
    ExactUniqueAscending,
}

/// One rootless ETF identity projection from a retained resident root.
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
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingEtfAdmission {
    ExistingOnly,
    ActiveOnly,
    Admit,
}

/// Direction through one exact resident map snapshot.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotDirection {
    Forward,
    Reverse,
}

/// Internal traversal order requested by a retained map consumer.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotOrder {
    /// Follow the current representation without preparing semantic key order.
    Representation,
    /// Visit keys in the existing exact-key snapshot order.
    ExactKey,
}

/// Exact list element requested from one resident map snapshot step.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotRole {
    Association,
    Key,
    Value,
}

/// Scalar progress from one method-atomic resident map snapshot step.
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

/// A bounded map snapshot publication with its exact association charge.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotBatchStep {
    Pending { reductions: usize },
    End,
    Advanced { associations: usize, has_more: bool },
}

/// Destination of one prepared yielding-BIF term build.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingBuildTarget {
    /// Atomically replace one retained root slot.
    Retained(YieldingRootId),
    /// Atomically publish the built term as this BIF's return value.
    Return,
}

/// Typed prepublication rejection from one yielding-resume operation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingResumeFailure {
    /// A stale, foreign, released, or malformed root ID was supplied.
    InvalidRoot,
    /// Root-slot, planner, or heap scratch allocation failed.
    Allocation,
    /// The nonwrapping resident wrapper generation space is exhausted.
    GenerationExhausted,
    /// A selected trace action's immutable program generation was replaced.
    TraceProgramGeneration,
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

/// Detached tracer identity carried into one selected trace publication.
/// No member contains a resident word or borrows the caller heap.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum YieldingTraceDestination {
    Process(dreamvm_term::Pid),
    Port(dreamvm_term::Port),
    Module {
        module: erly_symbols::Atom,
        state: dreamvm_term::OwnedTerm,
    },
}

/// Rootless process identity for an already parsed selected trace action.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum YieldingTraceTarget {
    /// An exact canonical process identifier.
    Process(dreamvm_term::Pid),
    /// An exact canonical Port subject, separate from its service actor.
    Port(dreamvm_term::Port),
    /// A registered process name resolved at the mutation boundary.
    Registered(erly_symbols::Atom),
    /// Existing processes across homes, optionally including future defaults.
    Processes { include_future: bool },
    /// Future processes, optionally requested through the all-domain `new` atom.
    NewProcesses { include_ports: bool },
    /// Future Ports in the canonical session default.
    NewPorts,
    /// Internal process-domain disable operation, including future processes.
    /// The public all-domain mapper must join ports before selecting this path.
    DisableAllProcesses,
    /// Disable all current tracees and future defaults; count canonical Live ports.
    DisableAll,
}

/// Result and flag rules for the existing selected trace mutation transaction.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum YieldingTrace4Purpose {
    /// Ordinary trace/4 returns the exact-process count and checks conflicts.
    Ordinary,
    /// A match body applies both masks and returns a boolean.
    MatchAction {
        /// Flags removed before enabling the request's flags.
        disable: u32,
        /// Exact provider generation of the authoritative match program.
        expected_generation: u64,
        /// Trace2/3 returns whether state changed; one-flag actions return true.
        return_changed: bool,
    },
}

/// One source-free exact-process `erts_internal:trace/4` settlement.
/// The yielding continuation pins the session magic-reference owner until
/// this request has either committed or been retired.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct YieldingTrace4Request {
    /// The validated current consumer selecting flag and terminal semantics.
    pub purpose: YieldingTrace4Purpose,
    pub session_id: u64,
    pub target: YieldingTraceTarget,
    pub enable: bool,
    pub flags: u32,
    /// With `enable=true`, `None` selects the live session's tracer. A
    /// tracer-less session is resolved to the caller PID before this request
    /// is admitted, so no selected association is left without a destination.
    /// With `enable=false` this value is ignored after flag-list validation.
    pub destination: Option<YieldingTraceDestination>,
}

/// Scalar answer from the target owner of one selected trace change.
///
/// An applied answer is emitted only after the session membership and the
/// live process event gate commit together. Other answers describe a refusal
/// before either effect, so the caller can preserve its exact terminal rules.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedTraceChangeOutcome {
    /// The target owner committed the change; `changed` serves match actions.
    Applied {
        /// Whether the session association changed during this transaction.
        changed: bool,
    },
    /// The target no longer has a live process owner.
    TargetGone,
    /// The validated request conflicts with an existing live association.
    Badarg,
    /// The retained session was explicitly destroyed before publication.
    MissingSession,
    /// The match-action provider generation no longer matches its request.
    StaleGeneration,
    /// Destination admission refused storage before any effect.
    Allocation,
    /// The admitted request was canceled or its producer retired unserved.
    Retired,
}

/// Progress of one module tracer's code qualification before flag parsing
/// advances to its state, How, or target validation.
///
/// This answer carries no callback capability. `Qualified` is valid only while
/// the exact yielding wrapper and current option retain the scheduler's
/// admitted cohort. Publication transfers that same cohort to the target.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingTracerModuleQualification {
    /// Preserve the current option and retry its existing admission.
    Pending,
    /// The module does not provide the required current tracer callbacks.
    Rejected,
    /// The scheduler retains the exact module's callback admission cohort.
    Qualified,
}

/// Terminal installed by the scheduler's selected trace settlement.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingTrace4Settlement {
    /// The same retained request awaits target-owner completion.
    Pending,
    Returned,
    Raised,
}

/// Object-safe receiver for one destination-scoped resident binary window.
///
/// The destination may invoke this visitor exactly once when it reports an
/// available window. The byte slice cannot escape the call.
#[doc(hidden)]
pub trait YieldingBinaryWindowVisitor {
    /// Observe one exact resident byte window.
    fn visit(&mut self, bytes: &[u8]);
}

/// Object-safe receiver for two destination-scoped resident binary windows.
///
/// The destination may invoke this visitor exactly once when both windows are
/// available. Neither byte slice can escape the call.
#[doc(hidden)]
pub trait YieldingBinaryWindowPairVisitor {
    /// Observe two exact resident byte windows together.
    fn visit(&mut self, left: &[u8], right: &[u8]);
}

/// Closed source-defined statistics parser failure identity.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InetStatsFunctionClauseKind {
    /// The original socket or Stats shape fails the prim_inet guard.
    Argument,
    /// A nonempty name list reaches its exact retained improper tail.
    ImproperTail {
        /// Number of names already validated by the recursive parser.
        encoded_names: usize,
    },
}

/// Closed source-defined option parser failure identity.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InetOptionsFunctionClauseKind {
    /// The original options shape fails the prim_inet guard.
    Argument,
    /// The recursive encoder reaches its exact retained improper tail.
    ImproperTail,
}

/// Source-free values in OTP's private `erlang:memory_1/2` record.
///
/// The selected memory query captures these once before it walks a list. An
/// improper tail uses the same snapshot in its failing argument frame; no VM
/// counter or resident term coordinate crosses this protocol.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YieldingMemoryRecord {
    /// Total allocated bytes.
    pub total: u64,
    /// Process memory bytes.
    pub processes: u64,
    /// Used process memory bytes.
    pub processes_used: u64,
    /// Non-process memory bytes.
    pub system: u64,
    /// Atom memory bytes.
    pub atom: u64,
    /// Used atom memory bytes.
    pub atom_used: u64,
    /// Binary memory bytes.
    pub binary: u64,
    /// Code memory bytes.
    pub code: u64,
    /// ETS memory bytes.
    pub ets: u64,
}

/// Scheduler-owned operations for one bounded yielding slice.
///
/// The implementation joins the exact resident root slab, process heap,
/// complete scheduler RootInventory, atom authority, and unpublished result
/// partition. Every mutating method is method-atomic. It either commits all
/// changed roots and policy state or leaves them byte-for-byte unchanged.
#[doc(hidden)]
pub trait YieldingResumeDestination {
    /// Admit the exact trace transaction without installing a BIF terminal.
    /// The destination retains its code permission in this yielding owner.
    fn admit_trace_transaction(
        &mut self,
    ) -> Result<YieldingTracerModuleQualification, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Qualify the current module option without installing a BIF terminal.
    ///
    /// A qualified answer requires a retained callback cohort for this exact
    /// wrapper and option. It cannot authorize a later module or publication
    /// without transferring that cohort through the selected trace request.
    fn qualify_tracer_module(
        &mut self,
        module: &erly_symbols::Atom,
    ) -> Result<YieldingTracerModuleQualification, YieldingResumeFailure> {
        let _ = module;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Publish a prepared session return and registry insertion under one
    /// retained trace admission. The registry owner calls the return action
    /// once, after reserving its insertion and before its infallible commit.
    #[allow(
        clippy::type_complexity,
        reason = "one purpose-specific scoped publication lends a once-only prepared return action"
    )]
    fn settle_trace_session_create(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        publication: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), YieldingResumeFailure>,
        ) -> Result<(), YieldingResumeFailure>,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (plan, publication);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Install the exact count or badarg terminal before publishing selected
    /// trace membership and its derived process flag aggregate.
    fn settle_trace4(
        &mut self,
        request: &YieldingTrace4Request,
    ) -> Result<YieldingTrace4Settlement, YieldingResumeFailure> {
        let _ = request;
        Err(YieldingResumeFailure::BackendInvariant)
    }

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

    /// Project one retained socket message's optional address.
    fn socket_message_address(
        &mut self,
        root: YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketAddress>,
        YieldingResumeFailure,
    > {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project at most `max_cells` binary I/O-vector list cells.
    fn socket_message_iov_prefix(
        &mut self,
        root: YieldingRootId,
        max_cells: usize,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketIovPrefix>,
        YieldingResumeFailure,
    > {
        let _ = (root, max_cells);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one retained socket message's optional control list.
    fn socket_message_controls(
        &mut self,
        root: YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<Vec<dreamvm_term::LexicalSocketControlMessage>>,
        YieldingResumeFailure,
    > {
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
    fn retain_etf_native_record_value_at(
        &mut self,
        root: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        let _ = (root, index);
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

    /// Whether OTP's iovec encoder references this binary's aligned payload.
    fn etf_iovec_scattered_payload(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<bool>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Retain one validated binary source for an OTP iovec payload element.
    fn etf_iovec_binary_source(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::PreparedResidentBinaryMatchSource>, YieldingResumeFailure>
    {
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

    /// Atomically prepend one source-relative binary range to a retained list.
    ///
    /// The destination reprojects `subject` from its current resident root,
    /// builds the range with OTP's small-copy or retained-backing rule, and
    /// replaces `parts` only after complete root-inventory admission. Every
    /// refusal leaves both roots and the list unchanged for retry.
    fn prepend_binary_part(
        &mut self,
        subject: YieldingRootId,
        parts: YieldingRootId,
        byte_start: u64,
        byte_len: u64,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (subject, parts, byte_start, byte_len);
        Err(YieldingResumeFailure::BackendInvariant)
    }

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

    /// Classify one retained integer by sign and machine-word magnitude
    /// without allocating or copying an arbitrary-precision value.
    fn integer_sign_magnitude(
        &mut self,
        root: YieldingRootId,
    ) -> Result<dreamvm_term::RegionSetIntegerSignMagnitude, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Copy a bounded little-endian integer magnitude window.
    ///
    /// The returned count is the complete limb count. A rejected projection
    /// leaves the retained root unchanged for the next reduction slice.
    fn copy_integer_limb_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        destination: &mut [u64],
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        let _ = (root, start, destination);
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

    /// Inspect the current owner/resource/buffer/read-ahead map roles.
    fn owner_resource_map_fields(
        &mut self,
        root: YieldingRootId,
        caller: &dreamvm_term::Pid,
        read_number: bool,
    ) -> Result<Option<dreamvm_term::RegionSetOwnerResourceMapFields>, YieldingResumeFailure> {
        let _ = (root, caller, read_number);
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

    /// Publish at most `limit` associations. A destination without a scalar
    /// batch route retains the exact one-association terminal.
    fn install_map_snapshot_batch(
        &mut self,
        snapshot: YieldingMapSnapshotId,
        accumulator: YieldingRootId,
        limit: usize,
    ) -> Result<YieldingMapSnapshotBatchStep, YieldingResumeFailure> {
        if limit == 0 || limit > 64 {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(
            match self.install_map_snapshot_step(snapshot, accumulator)? {
                YieldingMapSnapshotStep::Pending { reductions } => {
                    YieldingMapSnapshotBatchStep::Pending { reductions }
                }
                YieldingMapSnapshotStep::End => YieldingMapSnapshotBatchStep::End,
                YieldingMapSnapshotStep::Advanced { has_more } => {
                    YieldingMapSnapshotBatchStep::Advanced {
                        associations: 1,
                        has_more,
                    }
                }
            },
        )
    }

    /// Transfer one retained map root into a dynamically opened snapshot.
    fn open_map_snapshot(
        &mut self,
        map: YieldingRootId,
        direction: YieldingMapSnapshotDirection,
        role: YieldingMapSnapshotRole,
        order: YieldingMapSnapshotOrder,
    ) -> Result<Option<YieldingMapSnapshotId>, YieldingResumeFailure> {
        let _ = (map, direction, role, order);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Build one canonical map from retained key-value roots and replace the
    /// target. Success consumes every pair root; rejection preserves them.
    fn install_canonical_map(
        &mut self,
        target: YieldingRootId,
        pairs: &[(YieldingRootId, YieldingRootId)],
        order: YieldingCanonicalMapOrder,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (target, pairs, order);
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

    /// Atomically import one detached owner as the sole ExistingRoot role in
    /// a final return graph. Refusal publishes neither the owner nor a result.
    fn install_return_owned_term_build(
        &mut self,
        value: dreamvm_term::OwnedTerm,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (value, plan);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Import the complete retained source roles in one final return graph.
    fn install_return_owned_terms_build(
        &mut self,
        values: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (values, plan);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically publish one retained root as the BIF's return value.
    fn install_return_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure>;

    /// Publish a bounded canonical `%T` byte prefix into the exact retained
    /// match-spec diagnostic owner, without creating another term result.
    fn install_match_spec_diagnostic_bytes(
        &mut self,
        _bytes: &[u8],
    ) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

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

    /// Install one exact hash private-NIF structured error.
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

    /// Install the selected classic statistics parser's improper-tail error.
    ///
    /// The destination qualifies the retained `inet:getstat/1,2` origin and
    /// uses the original socket and Stats roles for the argument failure, or
    /// joins `tail` to its resident slab for an improper-list failure. The
    /// closed kind carries no caller-supplied MFA or stack. A refusal preserves
    /// both the exact source roles and parser progress.
    fn install_inet_stats_function_clause(
        &mut self,
        tail: YieldingRootId,
        kind: InetStatsFunctionClauseKind,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (tail, kind);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Install a qualified classic options parser failure with its exact tail.
    /// Validated encoder arities contain only source-defined 2 or 3.
    fn install_inet_options_function_clause(
        &mut self,
        tail: YieldingRootId,
        kind: InetOptionsFunctionClauseKind,
        encoded_arities: &[u8],
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (tail, kind, encoded_arities);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Install the qualified `erlang:memory_1/2` improper-tail failure.
    ///
    /// The destination joins the retained tail to the closed memory record
    /// and captures the original caller stack. Refusal retains both inputs.
    fn install_memory_function_clause(
        &mut self,
        tail: YieldingRootId,
        record: YieldingMemoryRecord,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (tail, record);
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
#[doc(hidden)]
pub struct YieldingResumeContext<'resume> {
    destination: &'resume mut dyn YieldingResumeDestination,
    terminal: YieldingResumeTerminal,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl<'resume> YieldingResumeContext<'resume> {
    /// Retain mutation exclusion for this exact trace continuation.
    ///
    /// # Errors
    /// Returns a failure when this context is terminal or admission fails.
    pub fn admit_trace_transaction(
        &mut self,
    ) -> Result<YieldingTracerModuleQualification, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.admit_trace_transaction()
    }

    /// Qualify one current module tracer option while leaving parsing active.
    ///
    /// The scheduler retains the callback admission; this scalar answer is
    /// neither a reusable module approval nor permission to publish a tracer.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if this context is terminal or its
    /// destination cannot qualify the exact current module option.
    pub fn qualify_tracer_module(
        &mut self,
        module: &erly_symbols::Atom,
    ) -> Result<YieldingTracerModuleQualification, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.qualify_tracer_module(module)
    }

    /// Publish the prepared session return and canonical registry together.
    ///
    /// # Errors
    /// Refuses a terminal context or unqualified publication before any effect.
    #[allow(
        clippy::type_complexity,
        reason = "the session registry lends its exact once-only publication closure"
    )]
    pub fn settle_trace_session_create(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        publication: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), YieldingResumeFailure>,
        ) -> Result<(), YieldingResumeFailure>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .settle_trace_session_create(plan, publication)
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

    /// Settle one source-free selected trace request through the scheduler's
    /// process owner and final destination transaction.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the trace request or its final transaction.
    pub fn settle_trace4(
        &mut self,
        request: &YieldingTrace4Request,
    ) -> Result<YieldingTrace4Settlement, YieldingResumeFailure> {
        self.require_active()?;
        match self.destination.settle_trace4(request) {
            Ok(YieldingTrace4Settlement::Pending) => Ok(YieldingTrace4Settlement::Pending),
            Ok(YieldingTrace4Settlement::Returned) => {
                self.terminal = YieldingResumeTerminal::Returned;
                Ok(YieldingTrace4Settlement::Returned)
            }
            Ok(YieldingTrace4Settlement::Raised) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(YieldingTrace4Settlement::Raised)
            }
            Err(error) => Err(error),
        }
    }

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
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained roots or requested semantic operation.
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
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained roots or requested semantic operation.
    pub fn portable_hash_range(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.portable_hash_range(root)
    }

    /// Advance one bounded portable hash over the exact retained source.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained roots or requested semantic operation.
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

    /// Read the lexical class of one retained ETF source.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained source projection.
    pub fn etf_term_class(
        &mut self,
        root: YieldingRootId,
    ) -> Result<dreamvm_term::LexicalTermClass, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_term_class(root)
    }

    /// Project one retained socket message's optional address.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained source projection.
    pub fn socket_message_address(
        &mut self,
        root: YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketAddress>,
        YieldingResumeFailure,
    > {
        self.require_active()?;
        self.destination.socket_message_address(root)
    }

    /// Project a bounded binary I/O-vector prefix from one retained message.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained source projection.
    pub fn socket_message_iov_prefix(
        &mut self,
        root: YieldingRootId,
        max_cells: usize,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketIovPrefix>,
        YieldingResumeFailure,
    > {
        self.require_active()?;
        self.destination.socket_message_iov_prefix(root, max_cells)
    }

    /// Project one retained socket message's optional control list.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained source projection.
    pub fn socket_message_controls(
        &mut self,
        root: YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<Vec<dreamvm_term::LexicalSocketControlMessage>>,
        YieldingResumeFailure,
    > {
        self.require_active()?;
        self.destination.socket_message_controls(root)
    }

    /// Read an ETF source identity when its class carries one.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained identity projection.
    pub fn etf_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<YieldingEtfIdentity>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_identity(root)
    }

    /// Read the header of one retained fun source.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained fun-header projection.
    pub fn etf_fun_header(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermFunHeader>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_fun_header(root)
    }

    /// Retain one fun environment value by index.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the fun root, environment index, or root retention.
    pub fn retain_etf_fun_environment(
        &mut self,
        root: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_etf_fun_environment(root, index)
    }

    /// Read one retained native record header.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained native record projection.
    pub fn etf_native_record_header(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermNativeRecordHeader>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_native_record_header(root)
    }

    /// Retain one native record value at its definition-order ordinal.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the native record root, requested ordinal, or root retention.
    pub fn retain_etf_native_record_value_at(
        &mut self,
        root: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .retain_etf_native_record_value_at(root, index)
    }

    /// Read the bit length of one retained bitstring source.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained bitstring projection.
    pub fn etf_bitstring_len(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_bitstring_len(root)
    }

    /// Observe whether an ETF source has a scattered payload.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained iovec payload projection.
    pub fn etf_iovec_scattered_payload(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<bool>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_iovec_scattered_payload(root)
    }

    /// Read the prepared binary source for ETF iovec construction.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained binary source preparation.
    pub fn etf_iovec_binary_source(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::PreparedResidentBinaryMatchSource>, YieldingResumeFailure>
    {
        self.require_active()?;
        self.destination.etf_iovec_binary_source(root)
    }

    /// Read one bounded bitstring chunk for ETF encoding.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained bitstring or requested chunk.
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

    /// Retain a nil root for ETF construction.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects nil-root retention.
    pub fn retain_etf_nil_root(&mut self) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_etf_nil_root()
    }

    /// Read the destination VM identity domain for ETF processing.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the VM identity-domain query.
    pub fn etf_identity_domain(
        &mut self,
    ) -> Result<dreamvm_term::VmIdentityDomain, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_identity_domain()
    }

    /// Resolve an atom through the selected ETF admission policy.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects atom resolution under the requested admission policy.
    pub fn resolve_etf_atom(
        &mut self,
        atom: &erly_symbols::Atom,
        admission: YieldingEtfAdmission,
    ) -> Result<bool, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.resolve_etf_atom(atom, admission)
    }

    /// Resolve an export through the selected ETF admission policy.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects export resolution under the requested admission policy.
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

    /// Recover the retained payload of a magic reference when available.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects magic-reference payload recovery.
    pub fn recover_etf_magic(
        &mut self,
        reference: &dreamvm_term::Ref,
    ) -> Result<Option<dreamvm_term::MagicPayload>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.recover_etf_magic(reference)
    }

    /// Publish one ordered MagicRef recovery association through the runtime
    /// identity authority.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects publication of the magic-reference recovery association.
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

    /// Prepend one exact subject range to a private retained list root.
    ///
    /// The range is expressed only as byte offsets. The destination retains
    /// or copies its backing according to the selected binary owner and
    /// commits the cons and list-root replacement together. A rejection does
    /// not consume either root or change this context's terminal state, so
    /// the continuation may retry the same part.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] for an unavailable or invalid root,
    /// range, build, or destination transaction.
    pub fn prepend_binary_part(
        &mut self,
        subject: YieldingRootId,
        parts: YieldingRootId,
        byte_start: u64,
        byte_len: u64,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .prepend_binary_part(subject, parts, byte_start, byte_len)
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

    /// Classify one retained integer without allocating an owned bignum.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection. A rejection leaves the root
    /// and context unchanged.
    pub fn integer_sign_magnitude(
        &mut self,
        root: YieldingRootId,
    ) -> Result<dreamvm_term::RegionSetIntegerSignMagnitude, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.integer_sign_magnitude(root)
    }

    /// Copy one bounded integer magnitude window without detaching the root.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection while keeping the root and context
    /// active for exact retry.
    pub fn copy_integer_limb_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        destination: &mut [u64],
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .copy_integer_limb_window(root, start, destination)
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

    /// Inspect native descriptor Data through its current retained map root.
    ///
    /// # Errors
    /// Returns a destination refusal without withdrawing the original root.
    pub fn owner_resource_map_fields(
        &mut self,
        root: YieldingRootId,
        caller: &dreamvm_term::Pid,
        read_number: bool,
    ) -> Result<Option<dreamvm_term::RegionSetOwnerResourceMapFields>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .owner_resource_map_fields(root, caller, read_number)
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

    /// Advance a bounded scalar prefix or the destination's ordinary single
    /// entry path, preserving the exact committed association count.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the snapshot, accumulator, or bounded advance.
    pub fn advance_map_snapshot_batch(
        &mut self,
        snapshot: YieldingMapSnapshotId,
        accumulator: YieldingRootId,
        limit: usize,
    ) -> Result<YieldingMapSnapshotBatchStep, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .install_map_snapshot_batch(snapshot, accumulator, limit)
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
        order: YieldingMapSnapshotOrder,
    ) -> Result<Option<YieldingMapSnapshotId>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .open_map_snapshot(map, direction, role, order)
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
        self.destination.install_canonical_map(
            target,
            pairs,
            YieldingCanonicalMapOrder::SourceOrder,
        )
    }

    /// Install producer-qualified strictly ascending unique exact keys.
    ///
    /// The producer retains qualification across retries. Success consumes
    /// every pair seat; refusal retains the cohort and target unchanged.
    ///
    /// # Errors
    /// Returns [`YieldingResumeFailure`] for a rejected destination transaction.
    pub fn replace_root_with_ordered_canonical_map(
        &mut self,
        target: YieldingRootId,
        pairs: &[(YieldingRootId, YieldingRootId)],
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.destination.install_canonical_map(
            target,
            pairs,
            YieldingCanonicalMapOrder::ExactUniqueAscending,
        )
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
    /// A rejected plan or destination install leaves the context active so
    /// the continuation can retry the same retained source.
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
        let plan = dreamvm_term::PreparedTermBuildPlan::build(local_roots.len(), build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_term_plan(plan, local_roots, YieldingBuildTarget::Return)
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

    /// Atomically import one detached owner into a final return envelope.
    /// The builder sees that owner as ExistingRoot ordinal zero. A rejected
    /// plan or destination leaves this context active; callers that may retry
    /// must retain their source and supply a fresh cheap owner clone.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal, the builder
    /// rejects the plan, or the destination rejects its atomic installation.
    pub fn return_owned_term_build(
        &mut self,
        value: dreamvm_term::OwnedTerm,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(1, build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_return_owned_term_build(value, plan)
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

    /// Build one result around immutable source roles retained by this call.
    /// A refusal leaves the context active and publishes no source role.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal, the builder
    /// rejects the plan, or the destination rejects its atomic installation.
    pub fn return_owned_terms_build(
        &mut self,
        values: Vec<dreamvm_term::OwnedTerm>,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(values.len(), build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_return_owned_terms_build(values, plan)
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

    /// Atomically publish one already prepared destination-local build plan.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects atomic publication.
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

    /// Publish the canonical match-spec diagnostic byte prefix and mark this
    /// yielding slice terminal only after its exact process owner accepts it.
    ///
    /// # Errors
    /// A refused publication leaves the continuation active for exact retry.
    pub fn return_match_spec_diagnostic_bytes(
        &mut self,
        bytes: &[u8],
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_match_spec_diagnostic_bytes(bytes) {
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
        match self.destination.install_return_root(root) {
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

    /// Atomically raise the canonical `badarg` exception.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the atomic exception publication.
    pub fn raise_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_badarg() {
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

    /// Atomically raise `badarg` with the canonical EEP-54 `badopt` cause.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects atomic publication.
    pub fn raise_badopt(&mut self) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_badopt() {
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

    /// Atomically raise `system_limit` from the current yielding BIF.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects atomic publication.
    pub fn raise_system_limit(&mut self) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_system_limit() {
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

    /// Atomically raise one generic `error:Reason` built from retained roots.
    /// A rejected build or destination publication leaves the context active
    /// so a continuation can retry the same retained reason.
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
        let plan = dreamvm_term::PreparedTermBuildPlan::build(local_roots.len(), build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_error_plan(plan, local_roots) {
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

    /// Raise the classic statistics parser's exact improper-tail exception.
    ///
    /// The destination captures the bounded canonical caller stack and adds
    /// only the source-defined `prim_inet` parser frames. No frame identity or
    /// raw execution word is accepted from the producer.
    ///
    /// # Errors
    ///
    /// Returns the typed destination rejection and restores this context to
    /// active so the same tail and validated-name count can be retried.
    pub fn raise_inet_stats_function_clause(
        &mut self,
        tail: YieldingRootId,
        kind: InetStatsFunctionClauseKind,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_inet_stats_function_clause(tail, kind)
        {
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

    /// Raise the retained options parser failure without accepting a stack
    /// or MFA from the producer. The destination qualifies inet:getopts/2.
    ///
    /// # Errors
    /// Returns the typed destination refusal with this context active for retry.
    pub fn raise_inet_options_function_clause(
        &mut self,
        tail: YieldingRootId,
        kind: InetOptionsFunctionClauseKind,
        encoded_arities: &[u8],
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_inet_options_function_clause(tail, kind, encoded_arities)
        {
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

    /// Raise the private `erlang:memory_1/2` improper-tail exception.
    ///
    /// A destination refusal leaves the continuation active with the same
    /// retained tail and source-free snapshot for an exact retry.
    ///
    /// # Errors
    ///
    /// Returns the typed destination refusal without publishing an exception.
    pub fn raise_memory_function_clause(
        &mut self,
        tail: YieldingRootId,
        record: YieldingMemoryRecord,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_memory_function_clause(tail, record)
        {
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
        match self.destination.install_length_badarg(original) {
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
/// Implementations are `Send` and own no resident roots, heap capability, or
/// retained projection. Opaque root IDs continue to name the process-owned
/// slab; moving this state does not authorize access to that slab. After a
/// complete resident transfer, the destination scheduler supplies a fresh
/// context under its canonical RunLease. The context and its lexical views
/// cannot cross that owner boundary. Shared concurrent access is not required.
#[doc(hidden)]
pub trait YieldingBifContinuation: Send + 'static {
    /// Run one bounded selected slice under the exact resident destination.
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure>;
}

/// One allocation-complete selected deferred-message build.
///
/// The semantic plan names only roots local to the process-owned builder. The
/// scheduler maps those ordinals into the complete destination inventory
/// before any heap mutation. A successful nonterminal build replaces the
/// builder's current partial root; a terminal build produces one tuple whose
/// children are the exact mailbox messages published at the retained signal
/// position.
#[doc(hidden)]
#[must_use = "a deferred-message build must install or remain unchanged"]
pub struct PreparedDeferredMessageBuild {
    plan: dreamvm_term::PreparedTermBuildPlan,
    local_roots: Box<[usize]>,
    reductions: u32,
    disposition: DeferredMessageBuildDisposition,
}

/// Publication shape selected by one prepared deferred-message build.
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
/// Implementations retain source-free input and may retain partially built
/// process words. Every retained process word must be exposed as a mutable
/// root so a collection between slices can relocate it; detached owned values
/// are not process GC roots. Builders require `Send`, but not `Sync`. Their
/// retained data must carry no scheduler-local projection or heap capability.
/// Moving a builder grants no access to its process words: those slots remain
/// part of the complete process inventory and can resume only after the same
/// original heap and all resident holders install under the new owner. The
/// original builder, including its slice progress, moves without reconstruction.
#[doc(hidden)]
pub trait DeferredMessageBuilder: Send + 'static {
    /// Prepare one bounded selected construction slice without changing the
    /// retained source or any resident root.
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
    fn selected_partial_root_mut(&mut self) -> Option<&mut dreamvm_term::ExecutionWord> {
        None
    }

    /// Advance scalar builder state after the prepared partial-root build has
    /// committed. No allocation or fallible work is permitted here.
    fn commit_selected_yield(&mut self) {}

    /// Visit every selected process-owned word retained across slices.
    ///
    /// The complete RootInventory is the only production consumer. Detached
    /// staging owners are not resident roots and must remain in their named
    /// move-only holder instead of entering this iterator.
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

#[cfg(test)]
mod deferred_builder_owner_tests {
    use super::DeferredMessageBuilder;
    use std::cell::Cell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct RetainedBuilder {
        progress: Cell<u64>,
        observed: Arc<AtomicU64>,
    }

    impl DeferredMessageBuilder for RetainedBuilder {
        fn commit_selected_yield(&mut self) {
            let next = self.progress.get() + 1;
            self.progress.set(next);
            self.observed.store(next, Ordering::Release);
        }

        fn execution_word_roots_mut(
            &mut self,
        ) -> Box<dyn Iterator<Item = &mut dreamvm_term::ExecutionWord> + '_> {
            Box::new(std::iter::empty())
        }

        fn term_root_count(&self) -> usize {
            0
        }
    }

    #[test]
    fn deferred_builder_moves_original_progress_without_requiring_sync() {
        let observed = Arc::new(AtomicU64::new(0));
        let builder: Box<dyn DeferredMessageBuilder> = Box::new(RetainedBuilder {
            progress: Cell::new(17),
            observed: Arc::clone(&observed),
        });
        let original = &*builder as *const dyn DeferredMessageBuilder as *const () as usize;
        let builder = std::thread::spawn(move || {
            let mut builder = builder;
            builder.commit_selected_yield();
            builder
        })
        .join()
        .expect("rootless deferred builder custody returns from its new thread");
        assert_eq!(observed.load(Ordering::Acquire), 18);
        assert_eq!(
            &*builder as *const dyn DeferredMessageBuilder as *const () as usize,
            original,
        );
    }
}

/// OTP source: `erts/emulator/beam/error.h`, line 207:
/// `#define DEFAULT_BACKTRACE_SIZE 8`
pub const DEFAULT_BACKTRACE_SIZE: usize = 8;

#[cfg(test)]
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
            match target {
                YieldingBuildTarget::Retained(root) => {
                    assert_eq!(root, self.valid);
                    assert_eq!(local_roots, &[self.valid]);
                }
                YieldingBuildTarget::Return => assert!(local_roots.is_empty()),
            }
            if self.reject_install {
                return Err(YieldingResumeFailure::RootInventory);
            }
            assert!(self.installed_target.is_none());
            self.installed_target = Some(self.valid);
            Ok(())
        }

        fn install_return_owned_term_build(
            &mut self,
            _value: dreamvm_term::OwnedTerm,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), YieldingResumeFailure> {
            self.install_attempts += 1;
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
    fn length_badarg_is_terminal_and_destination_failure_remains_retryable() {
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
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(rejecting.length_badarg, None);
    }

    #[test]
    fn return_term_rejection_retains_active_context_for_exact_retry() {
        let valid = root(1, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: true,
        };

        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.return_term(&[], |_, _| {
                Err(dreamvm_term::RegionSetTermBuildRejection::Allocation)
            }),
            Err(YieldingResumeFailure::Build)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 0);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.return_term(&[], |builder, _| {
                let value = builder.small(7)?;
                builder.select_result(value)
            }),
            Err(YieldingResumeFailure::RootInventory)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 1);
        assert_eq!(destination.installed_target, None);

        destination.reject_install = false;
        let mut context = YieldingResumeContext::new(&mut destination);
        context
            .return_term(&[], |builder, _| {
                let value = builder.small(7)?;
                builder.select_result(value)
            })
            .unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(destination.install_attempts, 2);
        assert_eq!(destination.installed_target, Some(valid));
    }

    #[test]
    fn owned_return_envelope_refusal_retains_active_context_for_exact_retry() {
        let valid = root(1, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: true,
        };
        let value = dreamvm_term::OwnedTerm::portable_small(17).unwrap();
        fn build<'build>(
            builder: &mut dreamvm_term::TermBuilder<'build>,
            roots: dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
            let source = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            let result = builder.tuple(&[ok, source])?;
            builder.select_result(result)
        }
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.return_owned_term_build(value.clone(), build),
            Err(YieldingResumeFailure::RootInventory)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 1);
        assert_eq!(destination.installed_target, None);

        destination.reject_install = false;
        let mut context = YieldingResumeContext::new(&mut destination);
        context.return_owned_term_build(value, build).unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(destination.install_attempts, 2);
        assert_eq!(destination.installed_target, Some(valid));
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
            _order: YieldingMapSnapshotOrder,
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
            order: YieldingCanonicalMapOrder,
        ) -> Result<(), YieldingResumeFailure> {
            assert_eq!(order, YieldingCanonicalMapOrder::SourceOrder);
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
    fn generic_late_error_rejection_retains_active_context_for_exact_retry() {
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
            context.raise_error(&[root], |_, _| {
                Err(dreamvm_term::RegionSetTermBuildRejection::Allocation)
            }),
            Err(YieldingResumeFailure::Build)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.error_calls, 0);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.raise_error(&[root], |builder, roots| {
                let reason = builder.existing(roots.get(0).unwrap())?;
                builder.select_result(reason)
            }),
            Err(YieldingResumeFailure::Build)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.error_calls, 1);

        destination.reject_error = false;
        let mut context = YieldingResumeContext::new(&mut destination);
        context
            .raise_error(&[root], |builder, roots| {
                let reason = builder.existing(roots.get(0).unwrap())?;
                builder.select_result(reason)
            })
            .unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Raised);
        assert_eq!(destination.error_calls, 2);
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
