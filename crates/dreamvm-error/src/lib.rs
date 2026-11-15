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
mod mailbox;
#[doc(hidden)]
pub mod resume;
mod stack_trace;
mod yielding;

pub(crate) fn build_term_byte_list<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    bytes: &[u8],
    mut tail: dreamvm_term::BuiltTerm<'build>,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let mut cache = [None; 256];
    for &byte in bytes.iter().rev() {
        let head = match cache[usize::from(byte)] {
            Some(cached) => cached,
            None => {
                let node = builder.small(i64::from(byte))?;
                cache[usize::from(byte)] = Some(node);
                node
            }
        };
        tail = builder.cons(head, tail)?;
    }
    Ok(tail)
}

#[doc(hidden)]
pub fn build_ok_bytes_plan(
    mut bytes: Vec<u8>,
    binary_mode: bool,
    header: u32,
) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection> {
    dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _| {
        let header = header as usize;
        let payload = if binary_mode {
            if header == 0 {
                builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?
            } else if header <= bytes.len() {
                if header <= 16 {
                    let mut prefix = [0u8; 16];
                    prefix[..header].copy_from_slice(&bytes[..header]);
                    bytes.drain(..header);
                    let tail = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                    build_term_byte_list(builder, &prefix[..header], tail)?
                } else {
                    let tail_bytes = bytes.split_off(header);
                    let tail =
                        builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(tail_bytes))?;
                    build_term_byte_list(builder, &bytes, tail)?
                }
            } else {
                let nil = builder.nil()?;
                build_term_byte_list(builder, &bytes, nil)?
            }
        } else {
            let nil = builder.nil()?;
            build_term_byte_list(builder, &bytes, nil)?
        };
        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
        let result = builder.tuple(&[ok, payload])?;
        builder.select_result(result)
    })
}

#[doc(hidden)]
pub fn build_prepend_match_pairs_plan(
    pairs: &[(u64, u64)],
) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection> {
    dreamvm_term::PreparedTermBuildPlan::build(1, move |builder, roots| {
        let tail = roots
            .get(0)
            .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let mut list = builder.existing(tail)?;
        for &(position, length) in pairs.iter().rev() {
            let position = builder.unsigned_integer(position)?;
            let length = builder.unsigned_integer(length)?;
            let tuple = builder.tuple(&[position, length])?;
            list = builder.cons(tuple, list)?;
        }
        builder.select_result(list)
    })
}

pub use app_env::AppEnvLookupError;
pub use catch_frame::CatchFrame;
pub use class::Class;
#[doc(hidden)]
pub use exception::{
    OwnedException, OwnedExceptionConstructionRejection, OwnedExceptionTermLayout,
    OwnedExceptionTermLayoutRejection, OwnedExceptionTermRole, OwnedExceptionTermRoleIter,
    RESIDENT_EXCEPTION_TERM_CAPACITY, ResidentException, ResidentExceptionInstallMetadata,
};
pub use flags::ExceptionFlags;
pub use mailbox::*;
pub use stack_trace::{Location, StackFrame, StackTrace};
pub use yielding::*;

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

/// Exact original unsent port-send attempt resumed after its drain wait.
/// This coordinate contains no argument, process pointer or heap capability.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusyPortSendResumeRequest {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
}

impl BusyPortSendResumeRequest {
    /// Retain the original send holder's nonwrapping generation and source IP.
    #[must_use]
    pub const fn new(generation: core::num::NonZeroU64, resume_ip: usize) -> Self {
        Self {
            generation,
            resume_ip,
        }
    }
    /// Original nonwrapping send-attempt generation, not a code generation.
    #[must_use]
    pub const fn generation(self) -> core::num::NonZeroU64 {
        self.generation
    }
    /// Original instruction, whose arguments remain resident.
    #[must_use]
    pub const fn resume_ip(self) -> usize {
        self.resume_ip
    }
}

/// Original direct Port command retained by its existing caller purpose.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusyPortCommandResumeRequest {
    resume_ip: usize,
}
impl BusyPortCommandResumeRequest {
    /// Qualify the original retained Port request, without granting authority.
    #[must_use]
    pub const fn new(resume_ip: usize) -> Self {
        Self { resume_ip }
    }
    /// Original call instruction, whose frame and source remain retained.
    #[must_use]
    pub const fn resume_ip(self) -> usize {
        self.resume_ip
    }
}

/// Actual unsent operation behind the original process's busy Port wait.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusyPortWait {
    /// Authored BEAM send with its original selected-send generation.
    Send(BusyPortSendResumeRequest),
    /// Direct Port command with its original retained caller purpose.
    Command(BusyPortCommandResumeRequest),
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
/// Sealed thread-bound return plan from immutable host data.
///
/// This host-only source seals a fresh rootless plan for each destination attempt
/// without repeating the underlying I/O or loader operation.
#[doc(hidden)]
pub trait RootlessReturnPlan: Send + 'static {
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
    return_source: Box<dyn RootlessReturnPlan + Send>,
}

impl PrimFileListDirResumeRequest {
    fn new(
        warnings: Vec<FilenameWarning>,
        return_source: Box<dyn RootlessReturnPlan + Send>,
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
    pub fn into_parts(self) -> (Vec<FilenameWarning>, Box<dyn RootlessReturnPlan + Send>) {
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

/// Retry-owned loader error and return source, with no resident or term word.
#[doc(hidden)]
#[must_use = "a loader file request must publish, retry, or retire"]
pub struct LoaderFileResumeRequest {
    error: LoaderFileError,
    return_source: Box<dyn RootlessReturnPlan + Send>,
}

impl LoaderFileResumeRequest {
    fn new(error: LoaderFileError, return_source: Box<dyn RootlessReturnPlan + Send>) -> Self {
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

    /// Atomically build and install `{ok, Payload}` from owned payload bytes.
    fn install_return_ok_bytes(
        &mut self,
        bytes: Vec<u8>,
        binary_mode: bool,
        header: u32,
    ) -> Result<(), ResumeFailure> {
        let plan = build_ok_bytes_plan(bytes, binary_mode, header)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::Build, false))?;
        self.install_return_term(plan)
    }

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

    /// Retire exactly one unsent busy attempt without publishing a result.
    fn install_busy_port_send_retry(
        &mut self,
        _request: BusyPortSendResumeRequest,
    ) -> Result<(), ResumeFailure> {
        Err(ResumeFailure::new(ResumeFailureKind::Install, false))
    }

    /// Reoffer only the original direct command retained by this caller.
    fn install_busy_port_command_retry(
        &mut self,
        _request: BusyPortCommandResumeRequest,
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

    /// Resume the original authored send at its unchanged instruction.
    ///
    /// # Errors
    /// Rejects a missing, stale, or already consumed busy-send holder.
    pub fn resume_busy_port_send(
        &mut self,
        request: BusyPortSendResumeRequest,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination.install_busy_port_send_retry(request)?;
        self.terminal = ResumeContextTerminal::Continued;
        Ok(ResumeDisposition {
            kind: ResumeDispositionKind::Continued,
        })
    }

    /// Resume the same unsent direct Port command after its drain wait.
    ///
    /// # Errors
    /// Rejects a missing, replaced, or already consumed original caller purpose.
    pub fn resume_busy_port_command(
        &mut self,
        request: BusyPortCommandResumeRequest,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination.install_busy_port_command_retry(request)?;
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

    /// Build and install `{ok, Payload}` from owned payload bytes.
    ///
    /// # Errors
    ///
    /// Returns a typed build or destination rejection. Calling a second
    /// terminal operation rejects.
    pub fn return_ok_bytes(
        &mut self,
        bytes: Vec<u8>,
        binary_mode: bool,
        header: u32,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        self.destination
            .install_return_ok_bytes(bytes, binary_mode, header)?;
        self.terminal = ResumeContextTerminal::Returned;
        Ok(ResumeDisposition::committed_return())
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
            Err(failure) if failure.is_retryable() => {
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
            Err(failure) if failure.is_retryable() => {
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
        return_source: Box<dyn RootlessReturnPlan + Send>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.settle_prim_file_list_dir_request(
            PrimFileListDirResumeRequest::new(warnings, return_source),
            None,
        )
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
        return_source: Box<dyn RootlessReturnPlan + Send>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.settle_loader_file_error_request(
            LoaderFileResumeRequest::new(error, return_source),
            None,
        )
    }

    fn settle_loader_file_error_request(
        &mut self,
        request: LoaderFileResumeRequest,
        existing: Option<Box<LoaderFileRetryRecipe>>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        match self.destination.install_loader_file_return(request) {
            Ok(()) => {
                self.terminal = ResumeContextTerminal::Returned;
                Ok(ResumeDisposition::committed_return())
            }
            Err(LoaderFileResumeRejection::Retry(request)) => {
                self.terminal = ResumeContextTerminal::Unattempted;
                let recipe: Box<LoaderFileRetryRecipe> = match existing {
                    Some(mut boxed) => {
                        boxed.request = Some(request);
                        boxed
                    }
                    None => Box::new(LoaderFileRetryRecipe {
                        request: Some(request),
                    }),
                };
                Ok(ResumeDisposition::retry(recipe))
            }
            Err(LoaderFileResumeRejection::Failed(failure)) => Err(failure),
        }
    }

    fn settle_prim_file_list_dir_request(
        &mut self,
        request: PrimFileListDirResumeRequest,
        existing: Option<Box<PrimFileListDirRetryRecipe>>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        self.begin_attempt()?;
        match self.destination.install_prim_file_list_dir_return(request) {
            Ok(()) => {
                self.terminal = ResumeContextTerminal::Returned;
                Ok(ResumeDisposition::committed_return())
            }
            Err(PrimFileListDirResumeRejection::Retry(request)) => {
                self.terminal = ResumeContextTerminal::Unattempted;
                let recipe: Box<PrimFileListDirRetryRecipe> = match existing {
                    Some(mut boxed) => {
                        boxed.request = Some(request);
                        boxed
                    }
                    None => Box::new(PrimFileListDirRetryRecipe {
                        request: Some(request),
                    }),
                };
                Ok(ResumeDisposition::retry(recipe))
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
    request: Option<PrimFileListDirResumeRequest>,
}

struct LoaderFileRetryRecipe {
    request: Option<LoaderFileResumeRequest>,
}

impl ResumeRecipe for LoaderFileRetryRecipe {
    fn resume(
        mut self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let request = self
            .request
            .take()
            .expect("a retry recipe retains its request before resume");
        context.settle_loader_file_error_request(request, Some(self))
    }
}

impl ResumeRecipe for PrimFileListDirRetryRecipe {
    fn resume(
        mut self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let request = self
            .request
            .take()
            .expect("a retry recipe retains its request before resume");
        context.settle_prim_file_list_dir_request(request, Some(self))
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

    /// Whether the same recipe may retry: a resource-shaped refusal with no
    /// contained retirement incident.
    fn is_retryable(&self) -> bool {
        !self.retirement_incident
            && matches!(
                self.kind,
                ResumeFailureKind::Resource
                    | ResumeFailureKind::RootInventory
                    | ResumeFailureKind::AtomResolution
                    | ResumeFailureKind::Build
                    | ResumeFailureKind::Install
            )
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
        list_dir_retries_remaining: usize,
        loader_file_attempts: usize,
        loader_file_retries_remaining: usize,
        loader_file_fail_after_retries: bool,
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
            if self.list_dir_retries_remaining > 0 {
                self.list_dir_retries_remaining -= 1;
                return Err(PrimFileListDirResumeRejection::retry(request));
            }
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

        fn install_loader_file_return(
            &mut self,
            request: LoaderFileResumeRequest,
        ) -> Result<(), LoaderFileResumeRejection> {
            self.loader_file_attempts += 1;
            if self.loader_file_retries_remaining > 0 {
                self.loader_file_retries_remaining -= 1;
                return Err(LoaderFileResumeRejection::retry(request));
            }
            if self.loader_file_fail_after_retries {
                return Err(LoaderFileResumeRejection::failed(ResumeFailure::new(
                    ResumeFailureKind::Install,
                    false,
                )));
            }
            let _plan = request.prepare_return_plan().map_err(|_| {
                LoaderFileResumeRejection::failed(ResumeFailure::new(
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
            OwnedExceptionTermLayout::default(),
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

    impl RootlessReturnPlan for TestListDirReturnSource {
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

    #[test]
    fn prim_file_list_dir_retry_reuses_allocation_across_repeated_refusals_and_retires_once() {
        let preparations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut destination = Destination {
            list_dir_retries_remaining: 3,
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
        let mut recipe = disposition.into_retry().expect("retry owns one recipe");
        let initial_ptr = (&*recipe as *const dyn ResumeRecipe) as *const ();

        for expected_attempt in 2..=3 {
            let mut context = ResumeContext::new(&mut destination);
            let disposition = recipe
                .resume(&mut context)
                .expect("refusal produces another retry disposition");
            assert!(disposition.retrying());
            assert_eq!(context.into_terminal(), ResumeContextTerminal::Unattempted);
            assert_eq!(destination.list_dir_attempts, expected_attempt);
            recipe = disposition.into_retry().expect("retry owns one recipe");
            assert_eq!(
                (&*recipe as *const dyn ResumeRecipe) as *const (),
                initial_ptr,
                "the retry recipe box must be reused across refusals"
            );
        }

        let mut context = ResumeContext::new(&mut destination);
        let disposition = recipe
            .resume(&mut context)
            .expect("the final attempt settles successfully");
        assert!(disposition.returned());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
        assert_eq!(destination.list_dir_attempts, 4);
        assert_eq!(preparations.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[test]
    fn loader_file_error_retry_reuses_allocation_across_repeated_refusals_and_final_failure() {
        let preparations = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pid = dreamvm_term::Pid::external(erly_symbols::Pid::new(
            Atom::known("nonode@nohost"),
            1,
            0,
            0,
        ));
        let error = LoaderFileError::new(
            pid,
            "test_target.beam".into(),
            "enoent".into(),
            LoaderFileOperation::GetFile,
        );
        let mut destination = Destination {
            loader_file_retries_remaining: 2,
            loader_file_fail_after_retries: true,
            ..Destination::default()
        };
        let mut context = ResumeContext::new(&mut destination);
        let disposition = context
            .return_loader_file_error(
                error,
                Box::new(TestListDirReturnSource(std::sync::Arc::clone(
                    &preparations,
                ))),
            )
            .expect("the first attempt retains an exact retry");
        assert!(disposition.retrying());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Unattempted);
        let mut recipe = disposition.into_retry().expect("retry owns one recipe");
        let initial_ptr = (&*recipe as *const dyn ResumeRecipe) as *const ();

        // Attempt 2: retry refusal reusing the recipe allocation.
        let mut context = ResumeContext::new(&mut destination);
        let disposition = recipe
            .resume(&mut context)
            .expect("refusal produces another retry disposition");
        assert!(disposition.retrying());
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Unattempted);
        assert_eq!(destination.loader_file_attempts, 2);
        recipe = disposition.into_retry().expect("retry owns one recipe");
        assert_eq!(
            (&*recipe as *const dyn ResumeRecipe) as *const (),
            initial_ptr,
            "the retry recipe box must be reused across refusals"
        );

        // Attempt 3: destination fails after retries are exhausted.
        let mut context = ResumeContext::new(&mut destination);
        let Err(failure) = recipe.resume(&mut context) else {
            panic!("final refusal produces failure");
        };
        assert_eq!(failure.kind(), ResumeFailureKind::Install);
        assert_eq!(context.into_terminal(), ResumeContextTerminal::Failed);
        assert_eq!(destination.loader_file_attempts, 3);
        assert_eq!(preparations.load(std::sync::atomic::Ordering::Relaxed), 0);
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
    /// One converted signal message, optionally followed by its owned token
    /// label in the same result tuple. The label is never another message.
    CompleteSignal { has_trace_label: bool },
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
    /// Original immutable sources for a deferred staged signal. These are not
    /// resident roots. The selected consumer retains this exact builder until
    /// heap and resident loans end, including rejection and cancellation.
    fn owned_inputs(&self) -> Option<&[dreamvm_term::OwnedTerm]> {
        None
    }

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
    /// move-only holder instead of entering this visitor.
    fn visit_execution_word_roots_mut<'roots>(
        &'roots mut self,
        visit: &mut dyn FnMut(&'roots mut dreamvm_term::ExecutionWord),
    );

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

        fn visit_execution_word_roots_mut<'roots>(
            &'roots mut self,
            _visit: &mut dyn FnMut(&'roots mut dreamvm_term::ExecutionWord),
        ) {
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

/// OTP source: `erts/emulator/beam/error.h`, line 206:
/// `#define MAX_BACKTRACE_SIZE 64`
pub const MAX_BACKTRACE_SIZE: usize = 64;
