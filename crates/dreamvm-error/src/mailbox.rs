//! Mailbox-await protocol: start requests, recipes, rejections, and the message resume contexts.

use crate::{ResumeContextTerminal, ResumeFailure, ResumeFailureKind};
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
        install_mailbox_terminal(
            &mut self.terminal,
            self.destination,
            MailboxResumeRequest::new(retirement, terminal),
        )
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
        install_mailbox_terminal(&mut self.terminal, self.destination, request)
    }

    /// Consume the context into its scheduler-observed terminal latch.
    #[must_use]
    pub fn into_terminal(self) -> ResumeContextTerminal {
        self.terminal
    }
}

/// The single-use terminal latch both mailbox contexts share: refuse a second
/// attempt, hold `Failed` while the destination decides, and restore
/// `Unattempted` only on a retryable refusal.
fn install_mailbox_terminal(
    terminal: &mut ResumeContextTerminal,
    destination: &mut dyn MailboxResumeDestination,
    request: MailboxResumeRequest,
) -> Result<MailboxResumeDisposition, ResumeFailure> {
    if *terminal != ResumeContextTerminal::Unattempted {
        return Err(ResumeFailure::new(ResumeFailureKind::Build, false));
    }
    *terminal = ResumeContextTerminal::Failed;
    match destination.install_mailbox_return(request) {
        Ok(()) => {
            *terminal = ResumeContextTerminal::Returned;
            Ok(MailboxResumeDisposition::committed())
        }
        Err(MailboxResumeRejection::Retry(request)) => {
            *terminal = ResumeContextTerminal::Unattempted;
            Ok(MailboxResumeDisposition::retry(request))
        }
        Err(MailboxResumeRejection::Failed(failure)) => Err(failure),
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
